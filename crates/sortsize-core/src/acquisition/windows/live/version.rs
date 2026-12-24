use super::{LiveProperties, LivePropertyRequest, display_text};
use std::{
    ffi::c_void,
    fs::File,
    io::{Read, Seek, SeekFrom},
    mem::size_of,
    os::windows::io::AsRawHandle,
    ptr::null_mut,
};
use windows_sys::Win32::{
    Foundation::{HANDLE, LocalFree},
    Storage::FileSystem::{VS_FIXEDFILEINFO, VerQueryValueW},
    System::LibraryLoader::{GetModuleHandleW, GetProcAddress},
};

struct VersionBlock {
    ptr: *mut c_void,
    len: usize,
}
impl Drop for VersionBlock {
    fn drop(&mut self) {
        unsafe { LocalFree(self.ptr) };
    }
}

fn dword(data: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        data.get(offset..)?.get(..4)?.try_into().ok()?,
    ))
}

// All resource directory offsets are relative to the resource directory RVA.
// Only inspect its index and the sizes of RT_VERSION leaves; version.dll does
// the actual resource selection and string interpretation. A hostile leaf's
// declared byte count must not control a native allocation.
fn entries(index: &[u8], offset: usize, limit: usize) -> Option<&[[u8; 8]]> {
    let tail = index.get(offset..)?;
    let header = tail.get(..16)?;
    let count = usize::from(u16::from_le_bytes([header[12], header[13]]))
        + usize::from(u16::from_le_bytes([header[14], header[15]]));
    if count > limit {
        return None;
    }
    Some(tail.get(16..16 + count * 8)?.as_chunks::<8>().0)
}

fn check_version_leaves(index: &[u8], base: u32, length: u32) -> Option<()> {
    const DIRECTORY: u32 = 1 << 31;
    let child = |entry: &[u8; 8]| {
        let value = dword(entry, 4)?;
        (value & DIRECTORY != 0).then_some((value & !DIRECTORY) as usize)
    };
    let root = entries(index, 0, 256)?;
    let mut version = root.iter().filter(|e| dword(&e[..], 0) == Some(16));
    let names = entries(index, child(version.next()?)?, 16)?;
    if version.next().is_some() || names.is_empty() {
        return None;
    }
    for name in names {
        let languages = entries(index, child(name)?, 64)?;
        if languages.is_empty() {
            return None;
        }
        for language in languages {
            let leaf = dword(language, 4)? as usize;
            let offset = dword(index, leaf)?.checked_sub(base)?;
            let size = dword(index, leaf.checked_add(4)?)?;
            if !(1..=256 * 1024).contains(&size) || offset.checked_add(size)? > length {
                return None;
            }
        }
    }
    Some(())
}

// SizeOfImage and the resource directory are declared independently of EOF.
// Bound both before handing the stable file to the native version reader.
fn bounded_image(mut file: &File) -> Option<()> {
    let length = file.metadata().ok()?.len();
    if length > 64 * 1024 * 1024 {
        return None;
    }
    let mut dos = [0; 64];
    file.seek(SeekFrom::Start(0)).ok()?;
    file.read_exact(&mut dos).ok()?;
    if &dos[..2] != b"MZ" {
        return None;
    }
    let pe = u32::from_le_bytes(dos[60..64].try_into().ok()?);
    file.seek(SeekFrom::Start(u64::from(pe))).ok()?;
    let mut header = [0; 24];
    file.read_exact(&mut header).ok()?;
    if &header[..4] != b"PE\0\0" {
        return None;
    }
    let size = usize::from(u16::from_le_bytes([header[20], header[21]]));
    let mut buffer = [0; 512];
    let optional = buffer.get_mut(..size)?;
    file.read_exact(optional).ok()?;
    let directory = match u16::from_le_bytes(optional.get(..2)?.try_into().ok()?) {
        0x10B => 96,  // PE32 data directories
        0x20B => 112, // PE32+
        _ => return None,
    };
    let word = |offset| dword(optional, offset);
    let image = word(56)?;
    let rva = word(directory + 16)?; // IMAGE_DIRECTORY_ENTRY_RESOURCE
    let resource_size = word(directory + 20)?;
    if word(directory - 4)? < 3
        || image > 128 * 1024 * 1024
        || rva == 0
        || !(16..=16 * 1024 * 1024).contains(&resource_size)
        || rva.checked_add(resource_size)? > image
    {
        return None;
    }
    let count = u16::from_le_bytes([header[6], header[7]]);
    // IMAGE_SECTION_HEADER is 40 bytes. The Windows loader accepts at most 96.
    if !(1..=96).contains(&count) {
        return None;
    }
    for _ in 0..count {
        let mut section = [0; 40];
        file.read_exact(&mut section).ok()?;
        let Some(delta) = rva.checked_sub(dword(&section, 12)?) else {
            continue;
        };
        let raw_len = dword(&section, 16)?;
        if delta >= raw_len || delta >= dword(&section, 8)? {
            continue;
        }
        if delta.checked_add(resource_size)? > raw_len {
            return None;
        }
        let start = u64::from(dword(&section, 20)?) + u64::from(delta);
        if start + u64::from(resource_size) > length {
            return None;
        }
        file.seek(SeekFrom::Start(start)).ok()?;
        let mut index = vec![0; resource_size.min(64 * 1024) as usize];
        file.read_exact(&mut index).ok()?;
        check_version_leaves(&index, rva, resource_size)?;
        file.seek(SeekFrom::Start(0)).ok()?;
        return Some(());
    }
    None
}

impl VersionBlock {
    fn load(file: &File) -> Option<Self> {
        bounded_image(file)?;
        // VerQueryValueW statically imports version.dll. Its documented
        // handle-based entry point is only available as a dynamic export.
        let module = unsafe { GetModuleHandleW(windows_sys::w!("version.dll")) };
        let proc =
            unsafe { GetProcAddress(module, c"GetFileVersionInfoByHandle".as_ptr().cast()) }?;
        type GetVersion = unsafe extern "system" fn(u32, HANDLE, *mut *mut c_void, *mut u32) -> i32;
        // SAFETY: documented GetFileVersionInfoByHandle ABI from version.dll.
        let get: GetVersion = unsafe { std::mem::transmute(proc) };
        let mut ptr = null_mut();
        let mut len = 0;
        // Zero flags: only the supplied file; do not request external MUI data.
        let ok = unsafe { get(0, file.as_raw_handle(), &mut ptr, &mut len) };
        let block = Self {
            ptr,
            len: len as usize,
        };
        (ok != 0 && !ptr.is_null() && (1..=256 * 1024).contains(&len)).then_some(block)
    }

    fn query(&self, key: &str, chars: bool) -> Option<&[u8]> {
        let key: Vec<_> = key.encode_utf16().chain([0]).collect();
        let mut value = null_mut();
        let mut len = 0;
        if unsafe { VerQueryValueW(self.ptr, key.as_ptr(), &mut value, &mut len) } == 0 {
            return None;
        }
        let start = (value as usize).checked_sub(self.ptr as usize)?;
        let bytes = (len as usize).checked_mul(if chars { 2 } else { 1 })?;
        if value.is_null() || start.checked_add(bytes)? > self.len {
            return None;
        }
        // SAFETY: returned range lies within our live LocalAlloc block.
        Some(unsafe { std::slice::from_raw_parts(value.cast::<u8>(), bytes) })
    }

    fn string(&self, field: &str) -> Option<String> {
        let translations = self.query(r"\VarFileInfo\Translation", false)?;
        for t in translations.as_chunks::<4>().0.iter().take(16) {
            let lang = u16::from_le_bytes([t[0], t[1]]);
            let page = u16::from_le_bytes([t[2], t[3]]);
            let key = format!(r"\StringFileInfo\{lang:04x}{page:04x}\{field}");
            if let Some(bytes) = self.query(&key, true) {
                let words: Vec<_> = bytes
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .copied()
                    .map(u16::from_le_bytes)
                    .take_while(|&w| w != 0)
                    .take(516)
                    .collect();
                if let Some(value) = display_text(&String::from_utf16_lossy(&words)) {
                    return Some(value);
                }
            }
        }
        None
    }

    fn numeric(&self) -> Option<String> {
        let root = self.query(r"\", false)?;
        if root.len() < size_of::<VS_FIXEDFILEINFO>() {
            return None;
        }
        // SAFETY: complete fixed-size POD structure in the OS version block.
        let info = unsafe { root.as_ptr().cast::<VS_FIXEDFILEINFO>().read_unaligned() };
        if info.dwSignature != 0xFEEF04BD {
            return None;
        }
        let (ms, ls) = (info.dwFileVersionMS, info.dwFileVersionLS);
        Some(format!(
            "{}.{}.{}.{}",
            ms >> 16,
            ms & 0xFFFF,
            ls >> 16,
            ls & 0xFFFF
        ))
    }
}

pub(super) fn collect(file: &File, request: LivePropertyRequest, result: &mut LiveProperties) {
    if let Some(info) = VersionBlock::load(file) {
        if request.version {
            result.version = info.string("FileVersion").or_else(|| info.numeric());
        }
        if request.description {
            result.description = info.string("FileDescription");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::check_version_leaves;

    #[test]
    fn declared_pe_leaf_must_fit_resource_and_budget() {
        let mut index = [0; 88];
        for dir in [0, 24, 48] {
            index[dir + 14] = 1;
        }
        index[16..20].copy_from_slice(&16u32.to_le_bytes()); // RT_VERSION
        index[20..24].copy_from_slice(&0x8000_0018u32.to_le_bytes());
        index[44..48].copy_from_slice(&0x8000_0030u32.to_le_bytes());
        index[68..72].copy_from_slice(&72u32.to_le_bytes());
        index[72..76].copy_from_slice(&0x1058u32.to_le_bytes());
        index[76..80].copy_from_slice(&64u32.to_le_bytes());
        assert_eq!(check_version_leaves(&index, 0x1000, 152), Some(()));
        assert_eq!(check_version_leaves(&index, 0x1000, 151), None);
        index[76..80].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(check_version_leaves(&index, 0x1000, u32::MAX), None);
        index[68..72].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(check_version_leaves(&index, 0x1000, 152), None);
    }
}
