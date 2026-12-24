use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;

/// Explorer appends a literal "|" inside the closing quote. It cannot occur in
/// a Windows filename and prevents a final backslash (e.g. C:\) eating the quote.
pub(crate) fn requested_root(
    mut args: impl Iterator<Item = OsString>,
) -> Result<Option<PathBuf>, &'static str> {
    if args.next().as_deref() != Some(std::ffi::OsStr::new("--explorer-scan")) {
        return Ok(None);
    }
    let invalid = "Invalid Windows Explorer scan argument";
    let argument = args.next().ok_or(invalid)?;
    let mut units: Vec<_> = argument.encode_wide().collect();
    if args.next().is_some()
        || units.pop() != Some(u16::from(b'|'))
        || units.contains(&u16::from(b'|'))
    {
        return Err(invalid);
    }
    let path = PathBuf::from(OsString::from_wide(&units));
    if path.is_absolute() {
        Ok(Some(path))
    } else {
        Err(invalid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Option<PathBuf>, &'static str> {
        requested_root(args.iter().map(OsString::from))
    }

    #[test]
    fn recognizes_only_the_explorer_launch_contract() {
        assert_eq!(parse(&[]), Ok(None));
        assert_eq!(parse(&["--other"]), Ok(None));
        for invalid in [
            vec![],
            vec!["C:\\"],
            vec!["|"],
            vec!["..|"],
            vec!["C:relative|"],
            vec!["C:\\bad|name|"],
            vec!["C:\\|", "extra"],
        ] {
            let mut args = vec!["--explorer-scan"];
            args.extend(invalid);
            assert!(parse(&args).is_err());
        }
    }

    #[test]
    fn preserves_root_unc_unicode_and_non_unicode_paths() {
        for path in [r"C:\", r"C:\données & 日本 %1 [a]\", r"\\server\share\"] {
            assert_eq!(
                parse(&["--explorer-scan", &format!("{path}|")]),
                Ok(Some(PathBuf::from(path)))
            );
        }
        let native = OsString::from_wide(&[67, 58, 92, 0xd800]);
        let mut argument = native.clone();
        argument.push("|");
        assert_eq!(
            requested_root([OsString::from("--explorer-scan"), argument].into_iter()),
            Ok(Some(PathBuf::from(native)))
        );
    }
}
