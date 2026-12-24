//! Type/status on the page preparation worker. Local Windows associations
//! receive a suffix only. Saved pages use the kind and suffix in the inventory.
use sortsize_store::inventory::Kind;
use std::path::Path;

#[cfg(windows)]
fn windows_label(extension: &std::ffi::OsStr) -> Option<String> {
    use std::{cell::RefCell, collections::VecDeque, ffi::OsString};
    type Labels = VecDeque<(OsString, Option<String>)>;
    thread_local! { static LABELS: RefCell<Labels> = const { RefCell::new(VecDeque::new()) }; }
    let key = extension.to_ascii_lowercase();
    LABELS.with_borrow_mut(|labels| {
        if let Some((_, label)) = labels.iter().find(|(ext, _)| ext == &key) {
            return label.clone();
        }
        let value = sortsize_core::file_type_label::windows_type_for_extension(&key);
        if labels.len() == 128 {
            labels.pop_front();
        }
        labels.push_back((key, value.clone()));
        value
    })
}

/// Type name registered for the extension, read only for a local scan.
#[cfg(windows)]
fn registered_label(extension: Option<&std::ffi::OsStr>, local_scan: bool) -> Option<String> {
    extension.filter(|_| local_scan).and_then(windows_label)
}
/// Only Windows registers type names for extensions.
#[cfg(not(windows))]
fn registered_label(_: Option<&std::ffi::OsStr>, _: bool) -> Option<String> {
    None
}

pub(super) fn label(path: &Path, kind: Kind, partial: bool, local_scan: bool) -> String {
    let base = match kind {
        Kind::Directory => tr!("Folder").to_owned(),
        Kind::File => {
            // Bound the cache key and the display value before cloning either.
            let extension = path
                .extension()
                .filter(|s| s.as_encoded_bytes().len() <= 64);
            registered_label(extension, local_scan).unwrap_or_else(|| {
                let file = tr!("File");
                extension
                    .and_then(|s| s.to_str())
                    .filter(|s| !s.is_empty() && s.chars().all(char::is_alphanumeric))
                    .map_or_else(|| file.to_owned(), |s| format!("{file} (.{s})"))
            })
        }
        Kind::Symlink => tr!("Skipped link").to_owned(),
        Kind::Special => tr!("Skipped special entry").to_owned(),
        Kind::Unknown => tr!("Unknown type").to_owned(),
    };
    if partial {
        format!("{base} · {}", tr!("Partial"))
    } else {
        base
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    #[test]
    fn type_cell_on_complete_partial_and_saved_pages() {
        crate::test_gate::hold();
        let _language = crate::presentation::Context {
            language: crate::locale::Language::English,
            ..Default::default()
        }
        .enter();
        let path = Path::new("unopened.docx");
        let expected =
            sortsize_core::file_type_label::windows_type_for_extension(path.extension().unwrap())
                .unwrap();
        assert_eq!(label(path, Kind::File, false, true), expected);
        assert_eq!(
            label(path, Kind::File, true, true),
            format!("{expected} · Partial")
        );
        assert_eq!(label(path, Kind::File, false, false), "File (.docx)");
        assert_eq!(label(path, Kind::Directory, false, true), "Folder");
    }
}
