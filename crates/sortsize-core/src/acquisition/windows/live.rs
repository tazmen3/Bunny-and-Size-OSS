//! Same-object metadata requests for an explicitly authorized local Details page.
use super::{directory, handle_identity, mft::device_name, strict::LocalPath};
use crate::acquisition::{
    Guard, SourceClass, contains_path,
    live_properties::{LiveProperties, LivePropertyRequest},
};
use std::{
    fs::{File, Metadata},
    os::windows::{ffi::OsStrExt, fs::MetadataExt, io::AsRawHandle},
    path::{Component, Path},
    ptr::null_mut,
    sync::atomic::{AtomicBool, Ordering},
};
use windows_sys::{Wdk::Storage::FileSystem::FILE_OPEN_NO_RECALL, Win32::Storage::FileSystem::*};

mod acl;
mod extents;
mod office;
mod version;

const EXCLUDED: u32 = FILE_ATTRIBUTE_REPARSE_POINT
    | FILE_ATTRIBUTE_OFFLINE
    | FILE_ATTRIBUTE_RECALL_ON_OPEN
    | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;

fn admitted(file: &File) -> Option<Metadata> {
    let m = file.metadata().ok()?;
    (m.file_attributes() & EXCLUDED == 0).then_some(m)
}

fn open_node(
    parent: windows_sys::Win32::Foundation::HANDLE,
    name: &[u16],
    acl: bool,
) -> Option<File> {
    let open = |access| {
        directory::nt_open(
            parent,
            name,
            FILE_READ_ATTRIBUTES | access,
            FILE_OPEN_NO_RECALL,
        )
    };
    if acl && let Ok(file) = open(READ_CONTROL) {
        return Some(file);
    }
    open(0).ok()
}

fn local_node(guard: &Guard, path: &Path, acl: bool, cancelled: &AtomicBool) -> Option<File> {
    if guard.evidence().0.class != SourceClass::Local
        || guard
            .internal_state()
            .is_some_and(|s| contains_path(s.root(), path))
    {
        return None;
    }
    guard.authorize_path(path).ok()?;
    LocalPath::parse(path)?;
    let relative = path.strip_prefix(guard.root()).ok()?;
    let mut device = device_name(guard).ok()?;
    device.push(92);
    let root_path = LocalPath::parse(guard.root())?;
    if path.components().count() > 256 {
        return None;
    }
    let mut root_parts = root_path
        .relative
        .split(|&v| v == 92)
        .filter(|s| !s.is_empty())
        .peekable();
    let mut parts = relative.components().peekable();
    let acl_on_root = acl && parts.peek().is_none();
    let mut file = open_node(
        null_mut(),
        &device,
        acl_on_root && root_parts.peek().is_none(),
    )?;
    while let Some(part) = root_parts.next() {
        if cancelled.load(Ordering::Relaxed) || !admitted(&file)?.is_dir() {
            return None;
        }
        file = open_node(
            file.as_raw_handle(),
            part,
            acl_on_root && root_parts.peek().is_none(),
        )?;
    }
    let root = admitted(&file)?;
    let expected = guard.evidence().1;
    let identity = handle_identity(&file, root.len(), root.is_dir()).ok()??;
    if !root.is_dir()
        || expected.identity != Some(identity)
        || expected.created.is_none()
        || expected.created != root.created().ok()
    {
        return None;
    }
    let excluded_id = guard.internal_state().and_then(|s| s.evidence().1.identity);
    while let Some(part) = parts.next() {
        if cancelled.load(Ordering::Relaxed) {
            return None;
        }
        let Component::Normal(name) = part else {
            return None;
        };
        let name: Vec<_> = name.encode_wide().collect();
        file = open_node(file.as_raw_handle(), &name, acl && parts.peek().is_none())?;
        let m = admitted(&file)?;
        if let Some(id) = excluded_id
            && handle_identity(&file, m.len(), m.is_dir()).ok()?? == id
        {
            return None;
        }
    }
    Some(file)
}

fn reopen_contents(file: &File) -> Option<File> {
    // Reopen the admitted object by handle, with read-data access checked by
    // the kernel. Denying concurrent writers stabilizes ZIP offsets and PE data.
    if !admitted(file)?.is_file() {
        return None;
    }
    // NtOpenFile with an empty relative name opens this file object itself.
    // Unlike Win32 ReOpenFile it accepts FILE_OPEN_NO_RECALL.
    let readable = directory::nt_open_with_share(
        file.as_raw_handle(),
        &[],
        FILE_READ_DATA | FILE_READ_ATTRIBUTES,
        FILE_OPEN_NO_RECALL,
        FILE_SHARE_READ,
    )
    .ok()?;
    admitted(&readable)?.is_file().then_some(readable)
}

fn ntfs_cluster_bytes(file: &File) -> Option<u64> {
    use windows_sys::{
        Wdk::{
            Storage::FileSystem::{FileFsSizeInformation, NtQueryVolumeInformationFile},
            System::SystemServices::FILE_FS_SIZE_INFORMATION,
        },
        Win32::System::IO::IO_STATUS_BLOCK,
    };
    if !directory::handle_is_ntfs(file) {
        return None;
    }
    let mut status = IO_STATUS_BLOCK::default();
    let mut info = FILE_FS_SIZE_INFORMATION::default();
    // Same pinned volume as the root. A mounted volume would require a
    // rejected reparse point. This query does not open a drive letter.
    let result = unsafe {
        NtQueryVolumeInformationFile(
            file.as_raw_handle(),
            &mut status,
            (&raw mut info).cast(),
            size_of_val(&info) as u32,
            FileFsSizeInformation,
        )
    };
    if result < 0 || status.Information < size_of_val(&info) {
        return None;
    }
    let bytes = u64::from(info.SectorsPerAllocationUnit) * u64::from(info.BytesPerSector);
    bytes.is_power_of_two().then_some(bytes)
}

pub(in crate::acquisition) fn read(
    guard: &Guard,
    path: &Path,
    request: LivePropertyRequest,
    cancelled: &AtomicBool,
) -> LiveProperties {
    let mut result = LiveProperties::default();
    if request == LivePropertyRequest::default() || cancelled.load(Ordering::Relaxed) {
        return result;
    }
    let Some(node) = local_node(guard, path, request.permissions, cancelled) else {
        return result;
    };
    if request.permissions && !cancelled.load(Ordering::Relaxed) {
        result.permissions = acl::describe(&node);
    }
    // The layout of this stream is available with FILE_READ_ATTRIBUTES alone.
    // Do not request FILE_READ_DATA as a side effect of selecting this column.
    if request.ntfs_external
        && !cancelled.load(Ordering::Relaxed)
        && admitted(&node).is_some_and(|m| m.is_file())
        && let Some(cluster) = ntfs_cluster_bytes(&node)
    {
        result.ntfs_external = extents::external_bytes(&node, cluster, cancelled);
    }
    let extension = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let pe = matches!(
        extension.as_str(),
        "exe" | "dll" | "sys" | "ocx" | "cpl" | "scr" | "mui" | "drv"
    );
    let office = matches!(
        extension.as_str(),
        "docx"
            | "docm"
            | "dotx"
            | "dotm"
            | "xlsx"
            | "xlsm"
            | "xltx"
            | "xltm"
            | "xlsb"
            | "xlam"
            | "pptx"
            | "pptm"
            | "ppsx"
            | "ppsm"
            | "potx"
            | "potm"
            | "ppam"
    );
    let wants_pe = pe && (request.version || request.description);
    let wants_doc = office && (request.author || request.last_saved || request.description);
    if (wants_pe || wants_doc)
        && !cancelled.load(Ordering::Relaxed)
        && let Some(file) = reopen_contents(&node)
    {
        if wants_pe {
            version::collect(&file, request, &mut result);
        } else if wants_doc {
            office::collect(file, request, &mut result, cancelled);
        }
    }
    result
}

fn display_text(s: &str) -> Option<String> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let mut chars = s.chars();
    let mut result: String = chars
        .by_ref()
        .take(256)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if chars.next().is_some() {
        result.push('…');
    }
    Some(result)
}
