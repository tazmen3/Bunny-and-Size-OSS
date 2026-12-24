//! External data clusters of one authorized synchronous NTFS file handle.
//! Resident data has no extent. The accounting excludes MFT records, other
//! streams and unallocated runs in sparse or compressed files.

use std::{
    fs::File,
    io,
    os::windows::{fs::MetadataExt, io::AsRawHandle},
    ptr::null_mut,
    sync::atomic::{AtomicBool, Ordering},
};
use windows_sys::Win32::{
    Foundation::{ERROR_HANDLE_EOF, ERROR_MORE_DATA},
    System::{IO::DeviceIoControl, Ioctl::FSCTL_GET_RETRIEVAL_POINTERS},
};

const PAGE_SIZE: usize = 4096;
const MAX_PAGES: usize = 128;

#[repr(align(8))]
struct Page([u8; PAGE_SIZE]);

// RETRIEVAL_POINTERS_BUFFER has a 16-byte header. Each mapping gives the
// exclusive next VCN and an LCN. Only whether the run is allocated escapes.
fn count_page(bytes: &[u8], start: i64) -> Option<(i64, u64)> {
    let count = u32::from_le_bytes(bytes.get(..4)?.try_into().ok()?) as usize;
    let first = i64::from_le_bytes(bytes.get(8..16)?.try_into().ok()?);
    if count == 0 || first != start || start < 0 {
        return None;
    }
    let runs = bytes.get(16..16_usize.checked_add(count.checked_mul(16)?)?)?;
    let mut previous = first;
    let mut used = 0_u64;
    for run in runs.as_chunks::<16>().0 {
        let next = i64::from_le_bytes(run[..8].try_into().ok()?);
        let lcn = i64::from_le_bytes(run[8..].try_into().ok()?);
        if next <= previous || lcn < -1 {
            return None;
        }
        if lcn != -1 {
            used = used.checked_add((next - previous) as u64)?;
        }
        previous = next;
    }
    Some((previous, used))
}

/// The caller supplies the cluster size of the guarded file's own NTFS volume.
/// Unsupported, interrupted, unstable and over-budget measurements stay unknown.
pub(super) fn external_bytes(
    file: &File,
    cluster_bytes: u64,
    cancelled: &AtomicBool,
) -> Option<u64> {
    if !cluster_bytes.is_power_of_two() || cancelled.load(Ordering::Relaxed) {
        return None;
    }
    let before = file.metadata().ok()?;
    if !before.is_file() {
        return None;
    }
    let mut buffer = Page([0_u8; PAGE_SIZE]);
    let mut start = 0_i64;
    let mut clusters = 0_u64;
    for _ in 0..MAX_PAGES {
        if cancelled.load(Ordering::Relaxed) {
            return None;
        }
        let mut returned = 0_u32;
        // SAFETY: this synchronous file handle and both aligned buffers remain
        // live until return; returned bounds every access to the output.
        let ok = unsafe {
            DeviceIoControl(
                file.as_raw_handle(),
                FSCTL_GET_RETRIEVAL_POINTERS,
                (&raw const start).cast(),
                size_of::<i64>() as u32,
                buffer.0.as_mut_ptr().cast(),
                PAGE_SIZE as u32,
                &mut returned,
                null_mut(),
            )
        };
        let error = if ok == 0 {
            Some(io::Error::last_os_error().raw_os_error()? as u32)
        } else {
            None
        };
        match error {
            // At initial VCN zero, no extents exist. EOF following MORE_DATA
            // contradicts the preceding page, e.g. concurrent truncation.
            Some(ERROR_HANDLE_EOF) if start == 0 => {}
            None | Some(ERROR_MORE_DATA) => {
                let (next, allocated) = count_page(buffer.0.get(..returned as usize)?, start)?;
                clusters = clusters.checked_add(allocated)?;
                start = next;
                if error.is_some() {
                    continue;
                }
            }
            Some(_) => return None,
        }
        let after = file.metadata().ok()?;
        if cancelled.load(Ordering::Relaxed)
            || before.len() != after.len()
            || before.last_write_time() != after.last_write_time()
            || before.file_attributes() != after.file_attributes()
        {
            return None;
        }
        return clusters.checked_mul(cluster_bytes);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{ffi::OsStr, os::windows::ffi::OsStrExt};
    use windows_sys::Win32::Storage::FileSystem::{GetDiskFreeSpaceW, GetVolumePathNameW};

    fn encoded(start: i64, pairs: &[(i64, i64)]) -> Vec<u8> {
        let mut data = Vec::from((pairs.len() as u32).to_le_bytes());
        data.extend_from_slice(&[0; 4]);
        data.extend_from_slice(&start.to_le_bytes());
        for (next, lcn) in pairs {
            data.extend_from_slice(&next.to_le_bytes());
            data.extend_from_slice(&lcn.to_le_bytes());
        }
        data
    }

    #[test]
    fn fragmented_pages_resume_at_next_vcn_and_exclude_holes() {
        let (next, first) = count_page(&encoded(0, &[(2, 0), (7, -1), (12, 400)]), 0).unwrap();
        let (end, second) = count_page(&encoded(next, &[(15, -1), (17, 200)]), next).unwrap();
        assert_eq!((next, end, first + second), (12, 17, 9));
    }

    #[test]
    fn rejects_truncated_discontinuous_or_nonprogressing_pages() {
        let data = encoded(0, &[(2, 2)]);
        for size in 0..data.len() {
            assert_eq!(count_page(&data[..size], 0), None);
        }
        for data in [
            encoded(0, &[]),
            encoded(1, &[(2, 0)]),
            encoded(0, &[(0, 0)]),
            encoded(0, &[(2, 3), (1, 4)]),
            encoded(0, &[(1, -2)]),
        ] {
            assert_eq!(count_page(&data, 0), None);
        }
    }

    fn cluster_bytes(dir: &std::path::Path) -> u64 {
        let path: Vec<u16> = OsStr::new(dir).encode_wide().chain([0]).collect();
        let mut volume = [0_u16; 32768];
        let (mut sectors, mut bytes) = (0_u32, 0_u32);
        // SAFETY: path is terminated, buffers and both output integers are valid.
        assert_ne!(
            unsafe { GetVolumePathNameW(path.as_ptr(), volume.as_mut_ptr(), volume.len() as u32) },
            0
        );
        // SAFETY: the volume path came from Windows; unused counts are optional.
        assert_ne!(
            unsafe {
                GetDiskFreeSpaceW(
                    volume.as_ptr(),
                    &mut sectors,
                    &mut bytes,
                    null_mut(),
                    null_mut(),
                )
            },
            0
        );
        u64::from(sectors) * u64::from(bytes)
    }

    #[test]
    fn native_ntfs_resident_and_nonresident_streams() {
        let dir = tempfile::tempdir().unwrap();
        if !super::super::super::directory::is_ntfs(dir.path()) {
            return;
        }
        let cluster = cluster_bytes(dir.path());
        let live = AtomicBool::new(false);
        for (name, length, expected) in [
            ("s", 3, 0),
            ("n", 5000, 5000_u64.div_ceil(cluster) * cluster),
        ] {
            let path = dir.path().join(name);
            std::fs::write(&path, vec![0x5a; length]).unwrap();
            let file = File::open(path).unwrap();
            assert_eq!(external_bytes(&file, cluster, &live), Some(expected));
            assert_eq!(external_bytes(&file, 0, &live), None);
            assert_eq!(external_bytes(&file, cluster, &AtomicBool::new(true)), None);
            if length == 5000 && expected / cluster >= 2 {
                assert_eq!(external_bytes(&file, 1_u64 << 63, &live), None);
            }
        }
    }

    #[test]
    fn native_sparse_file_traverses_multiple_pages_of_real_extents() {
        use std::{
            fs::OpenOptions,
            io::{Seek, SeekFrom, Write},
            ptr::null,
        };
        use windows_sys::Win32::{
            Storage::FileSystem::GetCompressedFileSizeW, System::Ioctl::FSCTL_SET_SPARSE,
        };
        let dir = tempfile::tempdir().unwrap();
        if !super::super::super::directory::is_ntfs(dir.path()) {
            return;
        }
        let cluster = cluster_bytes(dir.path());
        let path = dir.path().join("fragmented");
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .read(true)
            .open(&path)
            .unwrap();
        let mut returned = 0;
        // SAFETY: this test owns a newly created synchronous file, with no IO buffers.
        assert_ne!(
            unsafe {
                DeviceIoControl(
                    file.as_raw_handle(),
                    FSCTL_SET_SPARSE,
                    null(),
                    0,
                    null_mut(),
                    0,
                    &mut returned,
                    null_mut(),
                )
            },
            0
        );
        let stride = cluster.max(65536) * 4;
        for i in 0..300 {
            file.seek(SeekFrom::Start(i * stride)).unwrap();
            file.write_all(&[0x5a]).unwrap();
        }
        file.sync_all().unwrap();
        let start = 0_i64;
        let mut page = Page([0_u8; PAGE_SIZE]);
        // SAFETY: aligned buffers remain valid for the duration of synchronous I/O.
        let ok = unsafe {
            DeviceIoControl(
                file.as_raw_handle(),
                FSCTL_GET_RETRIEVAL_POINTERS,
                (&raw const start).cast(),
                size_of::<i64>() as u32,
                page.0.as_mut_ptr().cast(),
                PAGE_SIZE as u32,
                &mut returned,
                null_mut(),
            )
        };
        let error = io::Error::last_os_error().raw_os_error();
        assert_eq!((ok, error), (0, Some(ERROR_MORE_DATA as i32)));
        // Windows reports occupied bytes through this independent API for sparse files.
        let path_w: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let mut high = 0;
        // SAFETY: the UTF-16 path is terminated and the output integer is writable.
        let low = unsafe { GetCompressedFileSizeW(path_w.as_ptr(), &mut high) };
        assert_ne!(low, u32::MAX);
        let expected = (u64::from(high) << 32) | u64::from(low);
        assert!(expected > 0 && expected < file.metadata().unwrap().len());
        assert_eq!(
            external_bytes(&file, cluster, &AtomicBool::new(false)),
            Some(expected)
        );
    }
}
