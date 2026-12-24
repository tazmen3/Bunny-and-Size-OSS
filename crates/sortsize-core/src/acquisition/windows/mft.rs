//! Filtered NTFS layout queries. Never request names, extents or stream
//! contents. The same file ID may legitimately occur under several names.
use super::{directory, metadata::file_time, strict::LocalPath, *};
use crate::{MetadataValue, ValueAccuracy};
use std::{
    ffi::{OsStr, OsString},
    mem::offset_of,
    ptr::{null, null_mut},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};
use windows_sys::Wdk::Storage::FileSystem::FILE_OPEN_NO_RECALL;
use windows_sys::Win32::{
    Foundation::{FILETIME, GENERIC_READ},
    System::{IO::DeviceIoControl, Ioctl::*},
};

pub(super) const BATCH_SIZE: usize = 16;
const SPECIAL: u32 = FILE_ATTRIBUTE_DIRECTORY
    | FILE_ATTRIBUTE_REPARSE_POINT
    | FILE_ATTRIBUTE_COMPRESSED
    | FILE_ATTRIBUTE_SPARSE_FILE
    | FILE_ATTRIBUTE_OFFLINE
    | FILE_ATTRIBUTE_RECALL_ON_OPEN
    | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS
    | FILE_ATTRIBUTE_ENCRYPTED;

// Use the original local device registration, never a caller-provided device
// name. A pure HarddiskVolume number cannot smuggle a namespace component.
pub(super) fn device_name(guard: &Guard) -> io::Result<Vec<u16>> {
    let token = &guard.boundary.token;
    let (pairs, rest) = token.as_chunks::<2>();
    let name: Vec<_> = pairs
        .iter()
        .copied()
        .map(u16::from_le_bytes)
        .take_while(|&v| v != 0)
        .collect();
    let prefix: Vec<_> = r"\Device\HarddiskVolume".encode_utf16().collect();
    if guard.boundary.class != SourceClass::Local
        || !rest.is_empty()
        || !name
            .strip_prefix(&prefix[..])
            .is_some_and(|s| !s.is_empty() && s.iter().all(|c| (48..=57).contains(c)))
    {
        return Err(denied());
    }
    Ok(name)
}

pub(super) fn open_directory(guard: &Guard, path: &Path) -> io::Result<fs::File> {
    guard.authorize_path(path)?;
    let target = LocalPath::parse(path).ok_or_else(denied)?;
    let mut name = device_name(guard)?;
    name.push(u16::from(b'\\'));
    name.extend(target.relative);
    // Omit backup intent, including for the root of a drive. LIST_DIRECTORY
    // must succeed on this exact directory before an index buffer is opened.
    directory::nt_open(
        null_mut(),
        &name,
        FILE_READ_ATTRIBUTES | FILE_LIST_DIRECTORY,
        FILE_OPEN_NO_RECALL,
    )
}

#[derive(Debug, Default)]
pub(in crate::acquisition) struct MftSource {
    // A displayed inventory may retain its Guard long after acquisition. Only
    // live directory cursors keep a strong handle to the removable volume.
    volume: Mutex<Weak<Mutex<fs::File>>>,
    unavailable: AtomicBool,
    observations: AtomicU64,
}

impl MftSource {
    pub(in crate::acquisition) fn observations(&self) -> u64 {
        self.observations.load(Ordering::Relaxed)
    }
    pub(super) fn record(&self) {
        self.observations.fetch_add(1, Ordering::Relaxed);
    }
    pub(super) fn unavailable(&self) -> bool {
        self.unavailable.load(Ordering::Relaxed)
    }
    pub(super) fn volume(&self, guard: &Guard, serial: u64) -> Option<Arc<Mutex<fs::File>>> {
        let mut cached = self.volume.lock().ok()?;
        if let Some(volume) = cached.upgrade() {
            return Some(volume);
        }
        let name = device_name(guard).ok()?;
        let found = [FILE_READ_ATTRIBUTES, GENERIC_READ]
            .into_iter()
            .find_map(|rights| open_volume(&name, serial, rights).ok());
        let Some(file) = found else {
            self.unavailable.store(true, Ordering::Relaxed);
            return None;
        };
        let volume = Arc::new(Mutex::new(file));
        *cached = Arc::downgrade(&volume);
        Some(volume)
    }

    pub(super) fn batch(
        &self,
        volume: &Mutex<fs::File>,
        parent: &fs::File,
        serial: u64,
        candidates: Vec<(OsString, [u8; 16], u32)>,
        admit: impl Fn(&OsStr) -> io::Result<bool>,
        cancelled: &dyn Fn() -> bool,
    ) -> io::Result<Vec<Occurrence>> {
        let result = authorized_batch(parent, serial, candidates, admit, |ids| {
            // Restart resets the filters on this handle. Exactly one synchronous
            // query owns its cursor, with no continuation or unfiltered retries.
            let handle = volume.lock().map_err(|_| io::ErrorKind::Interrupted)?;
            if cancelled() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            layouts(&handle, ids)
        });
        match result {
            Ok(rows) => Ok(rows),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => Err(error),
            Err(error) => {
                if matches!(error.raw_os_error(), Some(1 | 5 | 50 | 87 | 1314)) {
                    self.unavailable.store(true, Ordering::Relaxed);
                }
                Ok(Vec::new())
            }
        }
    }
}

fn open_volume(name: &[u16], serial: u64, rights: u32) -> io::Result<fs::File> {
    let volume = directory::nt_open(null_mut(), name, rights, 0)?;
    let mut info = NTFS_VOLUME_DATA_BUFFER::default();
    let mut returned = 0;
    // SAFETY: live synchronous volume handle and complete writable structure.
    let ok = unsafe {
        DeviceIoControl(
            volume.as_raw_handle(),
            FSCTL_GET_NTFS_VOLUME_DATA,
            null(),
            0,
            (&raw mut info).cast(),
            size_of_val(&info) as u32,
            &mut returned,
            null_mut(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    if (returned as usize) < size_of_val(&info) || info.VolumeSerialNumber as u64 != serial {
        return Err(denied());
    }
    Ok(volume)
}

fn authorized_batch(
    parent: &fs::File,
    serial: u64,
    candidates: Vec<(OsString, [u8; 16], u32)>,
    admit: impl Fn(&OsStr) -> io::Result<bool>,
    query: impl FnOnce(&[u64]) -> io::Result<Vec<Layout>>,
) -> io::Result<Vec<Occurrence>> {
    let mut allowed = Vec::new();
    for (name, id, attrs) in candidates {
        if attrs & SPECIAL == 0
            && name != "."
            && name != ".."
            && admit(&name)?
            && let Ok(file) = Authorized::open(parent, name, id)
        {
            allowed.push(file);
        }
    }
    if allowed.is_empty() {
        return Ok(Vec::new());
    }
    let mut ids: Vec<_> = allowed.iter().map(|one| one.reference).collect();
    ids.sort_unstable();
    ids.dedup();
    let records = query(&ids)?;
    Ok(allowed
        .into_iter()
        .filter_map(|one| {
            let record = records.iter().find(|r| r.reference == one.reference)?;
            one.occurrence(serial, record)
        })
        .collect())
}

pub(super) struct Occurrence {
    name: OsString,
    id: [u8; 16],
    pub(super) stamp: Stamp,
}
impl Occurrence {
    pub(super) fn matches(&self, name: &OsStr, id: [u8; 16]) -> bool {
        self.name == name && self.id == id
    }
}

struct Authorized {
    name: OsString,
    id: [u8; 16],
    reference: u64,
    info: BY_HANDLE_FILE_INFORMATION,
    // Pin the file reference across the entire volume query, including reuse
    // and deletion races. Its metadata access was checked under this name.
    _file: fs::File,
}
impl Authorized {
    fn open(parent: &fs::File, name: OsString, id: [u8; 16]) -> io::Result<Self> {
        let units: Vec<_> = name.encode_wide().collect();
        if id[8..] != [0; 8]
            || units.is_empty()
            || matches!(units.last(), Some(32 | 46))
            || units.iter().any(|c| matches!(c, 0 | 47 | 58 | 92))
        {
            return Err(denied());
        }
        let file = directory::open_relative_options(
            parent,
            &units,
            FILE_READ_ATTRIBUTES,
            FILE_OPEN_NO_RECALL,
        )?;
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: the live authorized handle and complete output are valid for the call.
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let reference = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
        if reference == 0
            || reference.to_le_bytes() != id[..8]
            || info.nNumberOfLinks == 0
            || info.dwFileAttributes & SPECIAL != 0
        {
            return Err(denied());
        }
        Ok(Self {
            name,
            id,
            reference,
            info,
            _file: file,
        })
    }
    fn occurrence(self, serial: u64, record: &Layout) -> Option<Occurrence> {
        let info = self.info;
        if record.attrs != info.dwFileAttributes
            || record.length != (u64::from(info.nFileSizeHigh) << 32 | u64::from(info.nFileSizeLow))
        {
            return None;
        }
        let time = |t: FILETIME| {
            file_time((u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime)) as i64)
        };
        Some(Occurrence {
            name: self.name,
            id: self.id,
            stamp: Stamp {
                properties: NodeProperties {
                    allocated: MetadataValue::Known {
                        value: record.allocated,
                        accuracy: ValueAccuracy::Exact,
                    },
                    accessed: time(info.ftLastAccessTime).map_or(MetadataValue::Unknown, |value| {
                        MetadataValue::Known {
                            value,
                            accuracy: ValueAccuracy::Exact,
                        }
                    }),
                    owner: crate::EntryOwner::not_collected(),
                    windows: Some(WindowsFileProperties {
                        attributes: info.dwFileAttributes,
                        compressed_bytes: None,
                    }),
                },
                identity: Some(LocalFileId::Windows {
                    volume_serial: serial,
                    file_id: self.id,
                }),
                created: time(info.ftCreationTime),
                modified: time(info.ftLastWriteTime),
                length: record.length,
                directory: false,
                regular: true,
            },
        })
    }
}

#[repr(C)]
struct LayoutInput {
    count: u32,
    flags: u32,
    filter_type: i32,
    reserved: u32,
    ranges: [FILE_REFERENCE_RANGE; BATCH_SIZE],
}
const _: () =
    assert!(offset_of!(LayoutInput, ranges) == offset_of!(QUERY_FILE_LAYOUT_INPUT, Filter));

fn layouts(file: &fs::File, ids: &[u64]) -> io::Result<Vec<Layout>> {
    if ids.is_empty() || ids.len() > BATCH_SIZE {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut input = LayoutInput {
        count: ids.len() as u32,
        flags: QUERY_FILE_LAYOUT_RESTART
            | QUERY_FILE_LAYOUT_INCLUDE_STREAMS
            | QUERY_FILE_LAYOUT_INCLUDE_STREAMS_WITH_NO_CLUSTERS_ALLOCATED,
        filter_type: QUERY_FILE_LAYOUT_FILTER_TYPE_FILEID,
        reserved: 0,
        ranges: Default::default(),
    };
    for (range, &id) in input.ranges.iter_mut().zip(ids) {
        range.StartingFileReferenceNumber = id;
        range.EndingFileReferenceNumber = id;
    }
    #[repr(align(8))]
    struct Output([u8; 16 * 1024]);
    let mut output = Box::new(Output([0; 16 * 1024]));
    let mut returned = 0;
    // SAFETY: both aligned buffers live through the synchronous IOCTL. The
    // input only describes initialized singleton ranges for admitted files.
    let ok = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            FSCTL_QUERY_FILE_LAYOUT,
            (&raw const input).cast(),
            (offset_of!(LayoutInput, ranges) + ids.len() * size_of::<FILE_REFERENCE_RANGE>())
                as u32,
            output.0.as_mut_ptr().cast(),
            output.0.len() as u32,
            &mut returned,
            null_mut(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    output
        .0
        .get(..returned as usize)
        .and_then(|b| parse(b, ids))
        .ok_or_else(|| io::ErrorKind::InvalidData.into())
}

#[derive(Debug)]
struct Layout {
    reference: u64,
    attrs: u32,
    length: u64,
    allocated: u64,
}

fn field<const N: usize>(bytes: &[u8], at: usize) -> Option<[u8; N]> {
    bytes.get(at..at.checked_add(N)?)?.try_into().ok()
}
fn word(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(field(bytes, at)?))
}

fn parse(bytes: &[u8], allowed: &[u64]) -> Option<Vec<Layout>> {
    let count = word(bytes, offset_of!(QUERY_FILE_LAYOUT_OUTPUT, FileEntryCount))? as usize;
    let offset = word(bytes, offset_of!(QUERY_FILE_LAYOUT_OUTPUT, FirstFileOffset))? as usize;
    if count == 0 {
        return Some(Vec::new());
    }
    if count > allowed.len()
        || offset < size_of::<QUERY_FILE_LAYOUT_OUTPUT>()
        || !offset.is_multiple_of(8)
    {
        return None;
    }
    let mut files = bytes.get(offset..)?;
    let mut result: Vec<Layout> = Vec::new();
    let mut seen = Vec::new();
    for index in 0..count {
        let next = word(files, offset_of!(FILE_LAYOUT_ENTRY, NextFileOffset))? as usize;
        if (next == 0) != (index + 1 == count) || !next.is_multiple_of(8) {
            return None;
        }
        let (file, rest) = files.split_at_checked(if next == 0 { files.len() } else { next })?;
        if file.len() < size_of::<FILE_LAYOUT_ENTRY>()
            || word(file, offset_of!(FILE_LAYOUT_ENTRY, Version))? != 1
        {
            return None;
        }
        let reference = u64::from_le_bytes(field(
            file,
            offset_of!(FILE_LAYOUT_ENTRY, FileReferenceNumber),
        )?);
        if !allowed.contains(&reference) || seen.contains(&reference) {
            return None;
        }
        seen.push(reference);
        let attrs = word(file, offset_of!(FILE_LAYOUT_ENTRY, FileAttributes))?;
        let first = word(file, offset_of!(FILE_LAYOUT_ENTRY, FirstStreamOffset))? as usize;
        if first != 0 {
            if first < size_of::<FILE_LAYOUT_ENTRY>() || !first.is_multiple_of(8) {
                return None;
            }
            if let Some((length, allocated)) = default_stream(file.get(first..)?)?
                && attrs & SPECIAL == 0
            {
                result.push(Layout {
                    reference,
                    attrs,
                    length,
                    allocated,
                });
            }
        }
        files = rest;
    }
    Some(result)
}

fn default_stream(mut bytes: &[u8]) -> Option<Option<(u64, u64)>> {
    let mut found = None;
    loop {
        let next = word(bytes, offset_of!(STREAM_LAYOUT_ENTRY, NextStreamOffset))? as usize;
        if !next.is_multiple_of(8) {
            return None;
        }
        let (stream, rest) = bytes.split_at_checked(if next == 0 { bytes.len() } else { next })?;
        if word(stream, offset_of!(STREAM_LAYOUT_ENTRY, Version))? != 2 {
            return None;
        }
        let count = word(
            stream,
            offset_of!(STREAM_LAYOUT_ENTRY, StreamIdentifierLength),
        )? as usize;
        if !count.is_multiple_of(2) {
            return None;
        }
        let name = stream
            .get(offset_of!(STREAM_LAYOUT_ENTRY, StreamIdentifier)..)?
            .get(..count)?;
        let kind = word(stream, offset_of!(STREAM_LAYOUT_ENTRY, AttributeTypeCode))?;
        if kind == 0x80 && (name.is_empty() || name == b":\0:\0$\0D\0A\0T\0A\0") {
            // NTFS resident and special streams have distinct accounting.
            // Their strict handle is the authority for allocated bytes.
            if found.is_some()
                || word(stream, offset_of!(STREAM_LAYOUT_ENTRY, Flags))?
                    & STREAM_LAYOUT_ENTRY_RESIDENT
                    != 0
            {
                return Some(None);
            }
            let length =
                i64::from_le_bytes(field(stream, offset_of!(STREAM_LAYOUT_ENTRY, EndOfFile))?);
            let allocated = i64::from_le_bytes(field(
                stream,
                offset_of!(STREAM_LAYOUT_ENTRY, AllocationSize),
            )?);
            found = Some((length.try_into().ok()?, allocated.try_into().ok()?));
        }
        if next == 0 {
            return Some(found);
        }
        bytes = rest;
    }
}

#[cfg(test)]
mod tests;
