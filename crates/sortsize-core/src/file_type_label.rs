//! Current Windows file association, queried by extension alone.
use std::ffi::OsStr;

/// Pass the suffix returned by Path::extension(), without the dot. Call on
/// a worker and reuse each result for rows with the same extension.
#[cfg(windows)]
pub fn windows_type_for_extension(extension: &OsStr) -> Option<String> {
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
    use windows_sys::Win32::{
        Foundation::RPC_E_CHANGED_MODE,
        Storage::FileSystem::FILE_ATTRIBUTE_NORMAL,
        UI::Shell::{SHFILEINFOW, SHGFI_TYPENAME, SHGFI_USEFILEATTRIBUTES, SHGetFileInfoW},
    };

    // At most 64 UTF-16 code units. Reject prefixes, separators, ADS,
    // multi-part names and shell syntax before entering the shell adapter.
    if extension.is_empty() || extension.len() > 256 {
        return None;
    }
    let suffix = extension.to_str()?;
    if !suffix
        .chars()
        .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '+'))
        || suffix.encode_utf16().count() > 64
    {
        return None;
    }
    let name: Vec<_> = "BunnyType."
        .encode_utf16()
        .chain(suffix.encode_utf16())
        .chain([0])
        .collect();
    let mut info = SHFILEINFOW::default();
    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    if com.is_err() && com.0 != RPC_E_CHANGED_MODE {
        return None;
    }
    // SAFETY: NUL-terminated synthetic name, fixed-size output structure.
    // USEFILEATTRIBUTES skips source access. No icon, PIDL, or item is requested.
    let result = unsafe {
        SHGetFileInfoW(
            name.as_ptr(),
            FILE_ATTRIBUTE_NORMAL,
            &mut info,
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_USEFILEATTRIBUTES | SHGFI_TYPENAME,
        )
    };
    if com.is_ok() {
        // Balance S_OK and S_FALSE on this thread. An existing, differently
        // configured apartment belongs entirely to the caller.
        unsafe { CoUninitialize() };
    }
    if result == 0 {
        return None;
    }
    let buffer = info.szTypeName;
    let end = buffer.iter().position(|&w| w == 0)?;
    let text = String::from_utf16(&buffer[..end]).ok()?;
    let label = text.trim();
    (!label.is_empty() && !label.chars().any(char::is_control)).then(|| label.to_owned())
}

#[cfg(not(windows))]
pub fn windows_type_for_extension(_: &OsStr) -> Option<String> {
    None
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    #[test]
    fn resolves_docx_without_creating_a_document() {
        let label =
            windows_type_for_extension(OsStr::new("docx")).expect("Windows type description");
        assert_eq!(
            windows_type_for_extension(OsStr::new("DOCX")),
            Some(label.clone())
        );
        println!("Type Windows local pour .docx : {label}");
    }

    #[test]
    fn rejects_empty_or_non_extension_input() {
        for invalid in [
            "",
            ".docx",
            "../docx",
            r"\\server\docx",
            "file:stream",
            "*.docx",
            "zi\0p",
            &"x".repeat(65),
        ] {
            assert_eq!(windows_type_for_extension(OsStr::new(invalid)), None);
        }
    }
}
