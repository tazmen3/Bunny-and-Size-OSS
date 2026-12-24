use std::path::PathBuf;

/// Slint displays UTF-8; only the native value may be used until a user edit.
#[derive(Default)]
pub(crate) struct PathInput {
    selected: Option<(PathBuf, String)>,
}

impl PathInput {
    pub fn select(&mut self, path: PathBuf) -> String {
        let display = path.to_string_lossy().into_owned();
        self.selected = Some((path, display.clone()));
        display
    }

    pub fn edited(&mut self) {
        self.selected = None;
    }

    pub fn resolve(&self, text: &str) -> PathBuf {
        match &self.selected {
            Some((path, display)) if display == text => path.clone(),
            _ => typed(text),
        }
    }
}

/// A path typed by hand. Under Windows, `%NAME%` takes the value of the
/// environment variable, as in Explorer's address bar; a name that is not set
/// stays as typed. A native selection is never expanded.
#[cfg(windows)]
fn typed(text: &str) -> PathBuf {
    PathBuf::from(expand_variables(text, |name| std::env::var_os(name)))
}

#[cfg(not(windows))]
fn typed(text: &str) -> PathBuf {
    PathBuf::from(text)
}

#[cfg(any(windows, test))]
fn expand_variables(
    text: &str,
    lookup: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> std::ffi::OsString {
    let mut expanded = std::ffi::OsString::new();
    let mut rest = text;
    while let Some(start) = rest.find('%') {
        let after = &rest[start + 1..];
        let Some(length) = after.find('%') else {
            break;
        };
        let name = &after[..length];
        expanded.push(&rest[..start]);
        if name.is_empty() || name.contains(['\\', '/', ':']) {
            // Not a variable name: this % is part of the path.
            expanded.push("%");
            rest = after;
            continue;
        }
        match lookup(name) {
            Some(value) => expanded.push(value),
            None => expanded.push(&rest[start..start + length + 2]),
        }
        rest = &after[length + 1..];
    }
    expanded.push(rest);
    expanded
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_selection_and_manual_changes_are_distinct() {
        let mut input = PathInput::default();
        let path = PathBuf::from("été 日本語 avec espaces").join("long".repeat(100));
        let display = input.select(path.clone());
        assert_eq!(input.resolve(&display), path);
        assert_eq!(input.resolve("manual"), PathBuf::from("manual"));
        input.edited();
        assert_eq!(input.resolve(&display), PathBuf::from(display));
    }

    #[test]
    fn typed_variables_expand_only_when_set() {
        let lookup = |name: &str| match name {
            "TEMP" => Some(std::ffi::OsString::from(r"C:\Users\Nom\AppData\Local\Temp")),
            "A" => Some("un".into()),
            "B" => Some("deux".into()),
            _ => None,
        };
        let expand = |text| expand_variables(text, lookup);
        assert_eq!(
            expand(r"%TEMP%\BunnyRecette"),
            r"C:\Users\Nom\AppData\Local\Temp\BunnyRecette"
        );
        assert_eq!(expand(r"C:\%A%%B%\x"), r"C:\undeux\x");
        // Unknown, empty or path-like names, and a lone %, stay as typed.
        for text in [
            r"%INCONNU%\x",
            r"C:\100%\x",
            r"C:\%%\x",
            r"C:\a%\b%c",
            r"C:\a%:b%c",
            "%",
        ] {
            assert_eq!(expand(text), text);
        }
        // A name not set is kept whole; reading resumes after it.
        assert_eq!(expand(r"%INCONNU%A%\x"), r"%INCONNU%A%\x");
        assert_eq!(expand(r"C:\50%%A%"), r"C:\50%un");
    }

    #[cfg(windows)]
    #[test]
    fn typed_temp_resolves_but_native_selection_is_kept() {
        let Some(temp) = std::env::var_os("TEMP") else {
            return;
        };
        let mut input = PathInput::default();
        assert_eq!(
            input.resolve(r"%TEMP%\BunnyRecette"),
            std::path::Path::new(&temp).join("BunnyRecette")
        );
        let native = PathBuf::from(r"C:\dossier %TEMP% réel");
        let display = input.select(native.clone());
        assert_eq!(input.resolve(&display), native);
    }

    #[cfg(unix)]
    #[test]
    fn lossy_display_never_replaces_native_bytes_until_an_edit() {
        use std::os::unix::ffi::OsStringExt;
        let mut input = PathInput::default();
        let native = PathBuf::from(std::ffi::OsString::from_vec(b"/tmp/native-\xff".to_vec()));
        let display = input.select(native.clone());
        assert_eq!(input.resolve(&display), native);
        // An edit followed by undo to the same text is still manual input.
        input.edited();
        assert_ne!(input.resolve(&display), native);
        assert_eq!(input.resolve(&display), PathBuf::from(display));
    }

    #[cfg(windows)]
    #[test]
    fn unpaired_utf16_survives_native_selection() {
        use std::os::windows::ffi::OsStringExt;
        let native = PathBuf::from(std::ffi::OsString::from_wide(&[67, 58, 92, 0xd800]));
        let mut input = PathInput::default();
        let display = input.select(native.clone());
        assert_eq!(input.resolve(&display), native);
        input.edited();
        assert_ne!(input.resolve(&display), native);
    }
}
