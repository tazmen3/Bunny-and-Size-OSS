//! Predicates for recorded paths. Matching never opens the filesystem.
use globset::GlobBuilder;
use regex_automata::{meta::Regex, util::syntax};
use std::borrow::Cow;
use std::path::Path;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Syntax {
    Glob,
    Regex,
}

pub struct ViewFilter {
    includes: [Option<Regex>; 2],
    excludes: [Option<Regex>; 2],
    pub hide_empty: bool,
}

impl ViewFilter {
    /// Two alternative inclusions (name, path) and two exclusions.
    /// Exclusions win. A selected directory includes its descendants.
    pub fn compile(
        patterns: [&str; 4],
        mode: Syntax,
        hide_empty: bool,
    ) -> Result<Option<Self>, String> {
        if patterns.iter().all(|pattern| pattern.is_empty()) && !hide_empty {
            return Ok(None);
        }
        let compile = |pattern: &str, path: bool| -> Result<Option<Regex>, String> {
            if pattern.is_empty() {
                return Ok(None);
            }
            if pattern.len() > 1024 {
                return Err("1024".into());
            }
            let glob;
            let expression = if mode == Syntax::Glob {
                // In a Windows path glob a backslash separates components.
                // Regexes retain their own escaping, including \d and \p{L}.
                let windows_path = cfg!(windows) && path;
                let pattern = if windows_path {
                    Cow::Owned(pattern.replace('\\', "/"))
                } else {
                    Cow::Borrowed(pattern)
                };
                glob = GlobBuilder::new(&pattern)
                    .literal_separator(true)
                    .backslash_escape(!windows_path)
                    .case_insensitive(cfg!(windows))
                    .build()
                    .map_err(|e| e.to_string())?;
                glob.regex()
            } else {
                pattern
            };
            Regex::builder()
                .configure(
                    Regex::config()
                        .nfa_size_limit(Some(512 * 1024))
                        .dfa_size_limit(Some(128 * 1024))
                        .hybrid_cache_capacity(128 * 1024),
                )
                .syntax(syntax::Config::new().utf8(false))
                .build(expression)
                .map(Some)
                .map_err(|e| e.to_string())
        };
        Ok(Some(Self {
            includes: [compile(patterns[0], false)?, compile(patterns[1], true)?],
            excludes: [compile(patterns[2], false)?, compile(patterns[3], true)?],
            hide_empty,
        }))
    }

    pub fn includes_all(&self) -> bool {
        self.includes.iter().all(Option::is_none)
    }

    /// Match either the path relative to the selected root or the full path.
    /// Both are recorded paths, even when the original volume is offline.
    pub fn matches(&self, root: &Path, relative: &Path) -> (bool, bool) {
        let name = relative.file_name().unwrap_or_default().as_encoded_bytes();
        if self.includes[1].is_none() && self.excludes[1].is_none() {
            return (
                self.includes[0].as_ref().is_some_and(|r| r.is_match(name)),
                self.excludes[0].as_ref().is_some_and(|r| r.is_match(name)),
            );
        }
        let full = root.join(relative);
        let native = [
            relative.as_os_str().as_encoded_bytes(),
            full.as_os_str().as_encoded_bytes(),
        ];
        let paths = native.map(portable_spelling);
        let matches = |rules: &[Option<Regex>; 2]| {
            rules[0].as_ref().is_some_and(|r| r.is_match(name))
                || rules[1].as_ref().is_some_and(|r| {
                    paths.iter().any(|p| r.is_match(p.as_ref()))
                        || cfg!(windows) && native.iter().any(|p| r.is_match(p))
                })
        };
        (matches(&self.includes), matches(&self.excludes))
    }
}

pub(crate) fn portable_spelling(path: &[u8]) -> Cow<'_, [u8]> {
    #[cfg(windows)]
    if path.contains(&b'\\') {
        // A recorded verbatim drive/UNC path should also match the ordinary
        // spelling pasted from Explorer. Preserve every non-separator byte.
        let mut normalized = Vec::with_capacity(path.len());
        let path = if let Some(unc) = path.strip_prefix(br"\\?\UNC\") {
            normalized.extend_from_slice(b"//");
            unc
        } else {
            path.strip_prefix(br"\\?\").unwrap_or(path)
        };
        normalized.extend(path.iter().map(|&b| if b == b'\\' { b'/' } else { b }));
        return Cow::Owned(normalized);
    }
    Cow::Borrowed(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn view_filter_pattern_bounds_and_path_semantics() {
        assert!(ViewFilter::compile(["(", "", "", ""], Syntax::Regex, false).is_err());
        assert!(ViewFilter::compile(["[", "", "", ""], Syntax::Glob, false).is_err());
        assert!(ViewFilter::compile(["", "", &"a".repeat(1025), ""], Syntax::Glob, true).is_err());
        let rules = ViewFilter::compile(
            ["*.mov", "data/**/*.bin", "scratch*", "data/tmp/**"],
            Syntax::Glob,
            false,
        )
        .unwrap()
        .unwrap();
        let root = Path::new("corpus");
        assert_eq!(
            rules.matches(root, &Path::new("other").join("clip.mov")),
            (true, false)
        );
        assert_eq!(
            rules.matches(root, &Path::new("data").join("tmp").join("scratch.bin")),
            (true, true)
        );
        assert_eq!(
            rules.matches(root, Path::new("clip.mov.bak")),
            (false, false)
        );
        assert!(
            ViewFilter::compile(["", "", "", ""], Syntax::Glob, false)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn full_path_and_relative_regex_can_select_the_same_record() {
        let root = if cfg!(windows) {
            Path::new("C:/archives")
        } else {
            Path::new("/archives")
        };
        let full_glob = format!("{}/studio/**/*.mov", root.display());
        let rules = ViewFilter::compile(["", &full_glob, "", ""], Syntax::Glob, false)
            .unwrap()
            .unwrap();
        let entry = Path::new("studio").join("shoot").join("take.mov");
        assert_eq!(rules.matches(root, &entry), (true, false));
        assert_eq!(rules.matches(&root.join("other"), &entry), (false, false));
        let rules = ViewFilter::compile(
            ["", r"^studio/.*\.mov$", "", r"/shoot/"],
            Syntax::Regex,
            false,
        )
        .unwrap()
        .unwrap();
        assert_eq!(rules.matches(root, &entry), (true, true));
    }

    #[cfg(windows)]
    #[test]
    fn explorer_paths_match_verbatim_drive_and_unc_roots() {
        for (root, pattern) in [
            (r"\\?\C:\Films", r"c:\films\**\*.mov"),
            (r"\\?\UNC\NAS\Films", r"\\nas\films\**\*.mov"),
        ] {
            let rules = ViewFilter::compile(["", pattern, "", ""], Syntax::Glob, false)
                .unwrap()
                .unwrap();
            assert_eq!(
                rules.matches(Path::new(root), Path::new(r"Rushes\Clip.MOV")),
                (true, false)
            );
        }
    }
}
