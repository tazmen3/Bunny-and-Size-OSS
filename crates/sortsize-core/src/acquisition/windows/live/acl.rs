use std::{ffi::c_void, fs::File, os::windows::io::AsRawHandle, ptr::null_mut};
use windows_sys::Win32::{
    Foundation::{ERROR_SUCCESS, LocalFree},
    Security::{
        ACE_HEADER,
        Authorization::{GetSecurityInfo, SE_FILE_OBJECT},
        DACL_SECURITY_INFORMATION, GetAce,
    },
    Storage::FileSystem::{
        FILE_ALL_ACCESS, FILE_GENERIC_EXECUTE, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
    },
};

struct Descriptor(*mut c_void);
impl Drop for Descriptor {
    fn drop(&mut self) {
        unsafe { LocalFree(self.0) };
    }
}

fn rights(mask: u32) -> String {
    let rx = FILE_GENERIC_READ | FILE_GENERIC_EXECUTE;
    let modify = rx | FILE_GENERIC_WRITE | 0x10000; // DELETE
    match mask {
        FILE_ALL_ACCESS => "F".into(),
        m if m == modify => "M".into(),
        m if m == rx => "RX".into(),
        FILE_GENERIC_READ => "R".into(),
        FILE_GENERIC_WRITE => "W".into(),
        _ => format!("0x{mask:08X}"),
    }
}

fn sid(bytes: &[u8]) -> Option<String> {
    let header = bytes.get(..8)?;
    if header[0] != 1 || header[1] > 15 {
        return None;
    }
    let authority = header[2..]
        .iter()
        .fold(0u64, |acc, &b| (acc << 8) | u64::from(b));
    let authorities = bytes.get(8..8 + usize::from(header[1]) * 4)?;
    let mut name = format!("S-1-{authority}");
    for sub in authorities.as_chunks::<4>().0 {
        use std::fmt::Write;
        write!(&mut name, "-{}", u32::from_le_bytes(*sub)).ok()?;
    }
    Some(name)
}

fn entry(bytes: &[u8]) -> Option<String> {
    let sign = match *bytes.first()? {
        0 => "+",
        1 => "−",
        other => return Some(format!("ACE 0x{other:02X}")),
    };
    let mask = u32::from_le_bytes(bytes.get(4..8)?.try_into().ok()?);
    let principal = sid(bytes.get(8..)?)?;
    let mut flags = String::new();
    for (flag, name) in [
        (0x10, "(I)"),
        (1, "(OI)"),
        (2, "(CI)"),
        (8, "(IO)"),
        (4, "(NP)"),
    ] {
        if bytes[1] & flag != 0 {
            flags.push_str(name);
        }
    }
    Some(format!("{sign}{principal} {flags}{}", rights(mask)))
}

pub(super) fn describe(file: &File) -> Option<String> {
    let mut acl = null_mut();
    let mut descriptor = null_mut();
    // No privilege enablement, account lookup, SACL or parent DACL request.
    let status = unsafe {
        GetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            &mut acl,
            null_mut(),
            &mut descriptor,
        )
    };
    if status != ERROR_SUCCESS {
        return None;
    }
    let _descriptor = Descriptor(descriptor);
    if acl.is_null() {
        return Some("DACL NULL".into());
    }
    // SAFETY: GetSecurityInfo supplies the ACL in the live descriptor.
    let count = u32::from(unsafe { (*acl).AceCount });
    if count == 0 {
        return Some("DACL ∅".into());
    }
    let mut entries = Vec::new();
    for i in 0..count.min(12) {
        let mut ace = null_mut();
        if unsafe { GetAce(acl, i, &mut ace) } == 0 || ace.is_null() {
            return None;
        }
        // SAFETY: GetAce returns the complete ACE at index i in this OS descriptor.
        let size = usize::from(unsafe { (*ace.cast::<ACE_HEADER>()).AceSize });
        let bytes = unsafe { std::slice::from_raw_parts(ace.cast::<u8>(), size) };
        entries.push(entry(bytes)?);
    }
    if count > 12 {
        entries.push(format!("… (+{})", count - 12));
    }
    Some(entries.join(" · "))
}
