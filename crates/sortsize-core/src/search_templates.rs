//! Read-only access to the saved searches of the desktop Atelier (ADR 0097).
//!
//! The file belongs to the local profile and is written by the GUI only. This
//! reader serves the command line: it checks the envelope with the same
//! strictness as the GUI and returns, for each template, its name and its
//! `bunny-criteria-v1` expression. The `panel` form is kept opaque: only the
//! GUI interprets it. Any unknown format, field or criterion makes the whole
//! file unreadable; it is never interpreted at best and never rewritten here.
use crate::criteria::{self, Expr};
use serde::Deserialize;
use std::{
    collections::HashSet,
    fmt, fs,
    io::{self, Read},
    path::{Path, PathBuf},
};

/// Identifier of the file format. Another value makes the file unreadable.
pub const FORMAT: &str = "bunny-search-templates-v1";
pub const FILE_NAME: &str = "search-templates-v1.json";
pub const MAX_TEMPLATES: usize = 50;
/// Characters of a template name.
pub const MAX_NAME_CHARS: usize = 80;
pub const MAX_FILE_BYTES: u64 = 1024 * 1024;

/// One saved search, as the command line uses it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Template {
    pub name: String,
    pub criteria: Expr,
}

#[derive(Debug)]
pub enum ReadError {
    /// No file: no template was ever saved on this profile.
    Missing,
    Io(io::Error),
    TooLarge,
    /// Not JSON, unknown format or field, invalid name or criteria.
    Invalid(String),
}

impl fmt::Display for ReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing => write!(f, "no saved search file"),
            Self::Io(e) => write!(f, "saved search file cannot be read: {e}"),
            Self::TooLarge => write!(f, "saved search file exceeds {MAX_FILE_BYTES} bytes"),
            Self::Invalid(why) => write!(f, "saved search file is invalid: {why}"),
        }
    }
}

impl std::error::Error for ReadError {}

/// The file of the local profile, beside the display preferences
/// (`%APPDATA%\sortsize` on Windows, `$XDG_CONFIG_HOME/sortsize` or
/// `~/.config/sortsize` elsewhere). Relative variables are ignored.
pub fn default_path() -> Option<PathBuf> {
    resolve(|name| std::env::var_os(name))
}

fn resolve(env: impl Fn(&str) -> Option<std::ffi::OsString>) -> Option<PathBuf> {
    let absolute = |name| env(name).map(PathBuf::from).filter(|p| p.is_absolute());
    #[cfg(windows)]
    let base = absolute("APPDATA");
    #[cfg(not(windows))]
    let base = absolute("XDG_CONFIG_HOME").or_else(|| absolute("HOME").map(|p| p.join(".config")));
    base.map(|p| p.join("sortsize").join(FILE_NAME))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    format: String,
    templates: Vec<Entry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    name: String,
    panel: serde_json::Map<String, serde_json::Value>,
    criteria: serde_json::Value,
}

/// Reads and checks the whole file.
pub fn read(path: &Path) -> Result<Vec<Template>, ReadError> {
    let mut text = String::new();
    match fs::File::open(path) {
        Ok(file) => {
            file.take(MAX_FILE_BYTES + 1)
                .read_to_string(&mut text)
                .map_err(|e| match e.kind() {
                    io::ErrorKind::InvalidData => ReadError::Invalid("not UTF-8".into()),
                    _ => ReadError::Io(e),
                })?;
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Err(ReadError::Missing),
        Err(error) => return Err(ReadError::Io(error)),
    }
    if text.len() as u64 > MAX_FILE_BYTES {
        return Err(ReadError::TooLarge);
    }
    parse(&text)
}

/// Checks a file's text: see [`read`].
pub fn parse(text: &str) -> Result<Vec<Template>, ReadError> {
    let invalid = |why: String| ReadError::Invalid(why);
    let value: serde_json::Value =
        serde_json::from_str(text).map_err(|e| invalid(e.to_string()))?;
    if value.get("format").and_then(|f| f.as_str()) != Some(FORMAT) {
        return Err(invalid("unknown format".into()));
    }
    let file: File = serde_json::from_value(value).map_err(|e| invalid(e.to_string()))?;
    debug_assert_eq!(file.format, FORMAT);
    if file.templates.len() > MAX_TEMPLATES {
        return Err(invalid(format!("more than {MAX_TEMPLATES} templates")));
    }
    let mut names = HashSet::new();
    file.templates
        .into_iter()
        .map(|entry| {
            let name = entry.name.trim();
            if name.is_empty() || name.chars().count() > MAX_NAME_CHARS {
                return Err(invalid("template name is empty or too long".into()));
            }
            if !names.insert(name.to_lowercase()) {
                return Err(invalid(format!("duplicate template name {name:?}")));
            }
            let _ = entry.panel;
            let criteria = criteria::from_json(&entry.criteria.to_string())
                .map_err(|e| invalid(format!("template {name:?}: {e}")))?;
            Ok(Template {
                name: name.to_owned(),
                criteria,
            })
        })
        .collect()
}

/// The template with this name, case aside, as the GUI compares names.
pub fn find<'a>(templates: &'a [Template], name: &str) -> Option<&'a Template> {
    let name = name.trim().to_lowercase();
    templates.iter().find(|t| t.name.to_lowercase() == name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::criteria::{ExtensionTest, LengthBound};

    fn document(templates: &str) -> String {
        format!(r#"{{"format":"{FORMAT}","templates":[{templates}]}}"#)
    }

    fn entry(name: &str, expr: &Expr) -> String {
        format!(
            r#"{{"name":{},"panel":{{"name":""}},"criteria":{}}}"#,
            serde_json::to_string(name).unwrap(),
            criteria::to_json(expr)
        )
    }

    fn long_paths() -> Expr {
        Expr::PathLength(LengthBound { min: 260 })
    }

    #[test]
    fn reads_names_and_expressions_and_finds_case_aside() {
        let videos = Expr::Extension(ExtensionTest {
            values: vec!["mp4".into(), "mkv".into()],
            case_sensitive: false,
        });
        let text = document(&format!(
            "{},{}",
            entry("Chemins longs", &long_paths()),
            entry("  Vidéos ", &videos)
        ));
        let templates = parse(&text).unwrap();
        assert_eq!(templates.len(), 2);
        assert_eq!(templates[0].criteria, long_paths());
        assert_eq!(templates[1].name, "Vidéos");
        assert_eq!(find(&templates, "vidéos").unwrap().criteria, videos);
        assert!(find(&templates, "absent").is_none());
        assert!(parse(&document("")).unwrap().is_empty());
    }

    #[test]
    fn refuses_anything_unknown_or_out_of_bounds() {
        let good = entry("A", &long_paths());
        let cases = [
            "not json".to_owned(),
            format!(r#"{{"format":"bunny-search-templates-v2","templates":[{good}]}}"#),
            format!(r#"{{"format":"{FORMAT}","templates":[{good}],"extra":1}}"#),
            document(&good.replace(r#""panel""#, r#""unknown":1,"panel""#)),
            document(&good.replace(r#"{"name":""}"#, "[]")),
            document(&format!("{good},{}", entry("a", &long_paths()))),
            document(&entry(" ", &long_paths())),
            document(&entry(&"n".repeat(MAX_NAME_CHARS + 1), &long_paths())),
            document(&good.replace(criteria::FORMAT, "bunny-criteria-v2")),
            document(&good.replace("path_length", "path_width")),
            document(
                &(0..=MAX_TEMPLATES)
                    .map(|i| entry(&format!("T{i}"), &long_paths()))
                    .collect::<Vec<_>>()
                    .join(","),
            ),
        ];
        for text in cases {
            assert!(
                matches!(parse(&text), Err(ReadError::Invalid(_))),
                "accepted: {text}"
            );
        }
    }

    #[test]
    fn missing_and_oversized_files_are_distinct() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        assert!(matches!(read(&path), Err(ReadError::Missing)));
        fs::write(&path, vec![b' '; MAX_FILE_BYTES as usize + 1]).unwrap();
        assert!(matches!(read(&path), Err(ReadError::TooLarge)));
        fs::write(&path, document(&entry("A", &long_paths()))).unwrap();
        assert_eq!(read(&path).unwrap()[0].name, "A");
    }

    #[test]
    fn default_path_sits_beside_the_display_preferences() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(k, _)| *k == name)
                    .map(|(_, v)| std::ffi::OsString::from(v))
            }
        };
        #[cfg(not(windows))]
        {
            assert_eq!(
                resolve(env(&[("XDG_CONFIG_HOME", "/x"), ("HOME", "/h")])),
                Some(PathBuf::from("/x/sortsize").join(FILE_NAME))
            );
            assert_eq!(
                resolve(env(&[("XDG_CONFIG_HOME", "relative"), ("HOME", "/h")])),
                Some(PathBuf::from("/h/.config/sortsize").join(FILE_NAME))
            );
            assert_eq!(resolve(env(&[])), None);
        }
        #[cfg(windows)]
        {
            assert_eq!(
                resolve(env(&[("APPDATA", r"C:\Users\u\AppData\Roaming")])),
                Some(PathBuf::from(r"C:\Users\u\AppData\Roaming\sortsize").join(FILE_NAME))
            );
            assert_eq!(resolve(env(&[("APPDATA", "relative")])), None);
        }
    }
}
