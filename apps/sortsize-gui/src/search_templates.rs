//! Saved searches of the Atelier panel (ADR 0097): the form as typed and its
//! `bunny-criteria-v1` expression, in one file of the local profile.
use crate::search_criteria::Panel;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

/// Identifier of the file format. Another value makes the file unreadable.
/// Shared with the read-only reader of the command line.
pub(crate) const FORMAT: &str = sortsize_core::search_templates::FORMAT;
pub(crate) const MAX_TEMPLATES: usize = sortsize_core::search_templates::MAX_TEMPLATES;
/// Characters of a template name.
pub(crate) const MAX_NAME_CHARS: usize = sortsize_core::search_templates::MAX_NAME_CHARS;
const MAX_FILE_BYTES: u64 = sortsize_core::search_templates::MAX_FILE_BYTES;

/// Beside the display preferences, which it never moves or rewrites.
pub(crate) fn config_path() -> Option<PathBuf> {
    crate::preferences_store::config_path()
        .map(|path| path.with_file_name(sortsize_core::search_templates::FILE_NAME))
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Template {
    pub name: String,
    pub panel: Panel,
    /// The `bunny-criteria-v1` document of the panel, written at each save
    /// for other readers; the panel never reads it back (ADR 0097).
    pub criteria: serde_json::Value,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    format: String,
    templates: Vec<Template>,
}

/// Why a template cannot be saved or removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// The file could not be read: it is left untouched.
    Unreadable,
    EmptyName,
    NameTooLong,
    /// A template has this name; saving again replaces it.
    Exists(usize),
    Full,
    TooLarge,
    Write,
}

pub(crate) struct Library {
    path: PathBuf,
    templates: Vec<Template>,
    readable: bool,
}

impl Library {
    /// Reads the file; a missing file is an empty library. Any other
    /// failure leaves the library empty and refuses every write.
    pub(crate) fn open(path: PathBuf) -> Self {
        let templates = read(&path);
        Self {
            readable: templates.is_some(),
            templates: templates.unwrap_or_default(),
            path,
        }
    }

    pub(crate) fn readable(&self) -> bool {
        self.readable
    }

    pub(crate) fn names(&self) -> Vec<String> {
        self.templates.iter().map(|t| t.name.clone()).collect()
    }

    pub(crate) fn get(&self, index: usize) -> Option<&Template> {
        self.templates.get(index)
    }

    /// Index of the template with this name, case aside.
    pub(crate) fn find(&self, name: &str) -> Option<usize> {
        let name = name.trim().to_lowercase();
        self.templates
            .iter()
            .position(|t| t.name.to_lowercase() == name)
    }

    /// Saves `panel` under `name`. An existing name is refused unless
    /// `replace` is set, which keeps its place in the list.
    pub(crate) fn save(
        &mut self,
        name: &str,
        panel: Panel,
        criteria: serde_json::Value,
        replace: bool,
    ) -> Result<usize, Refusal> {
        if !self.readable {
            return Err(Refusal::Unreadable);
        }
        let name = name.trim();
        if name.is_empty() {
            return Err(Refusal::EmptyName);
        }
        if name.chars().count() > MAX_NAME_CHARS {
            return Err(Refusal::NameTooLong);
        }
        let template = Template {
            name: name.to_owned(),
            panel,
            criteria,
        };
        let mut next = self.templates.clone();
        let index = match self.find(name) {
            Some(index) if replace => {
                next[index] = template;
                index
            }
            Some(index) => return Err(Refusal::Exists(index)),
            None if next.len() >= MAX_TEMPLATES => return Err(Refusal::Full),
            None => {
                next.push(template);
                next.len() - 1
            }
        };
        self.write(next)?;
        Ok(index)
    }

    pub(crate) fn remove(&mut self, index: usize) -> Result<(), Refusal> {
        if !self.readable {
            return Err(Refusal::Unreadable);
        }
        let mut next = self.templates.clone();
        if index < next.len() {
            next.remove(index);
            self.write(next)?;
        }
        Ok(())
    }

    /// Replaces the file atomically; the list changes only once written.
    fn write(&mut self, templates: Vec<Template>) -> Result<(), Refusal> {
        let file = File {
            format: FORMAT.into(),
            templates,
        };
        let text = serde_json::to_string_pretty(&file).map_err(|_| Refusal::Write)?;
        if text.len() as u64 > MAX_FILE_BYTES {
            return Err(Refusal::TooLarge);
        }
        write(&self.path, text.as_bytes()).map_err(|_| Refusal::Write)?;
        self.templates = file.templates;
        Ok(())
    }
}

fn read(path: &Path) -> Option<Vec<Template>> {
    let mut text = String::new();
    match fs::File::open(path) {
        Ok(file) => {
            file.take(MAX_FILE_BYTES + 1).read_to_string(&mut text).ok()?;
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Some(Vec::new()),
        Err(_) => return None,
    }
    if text.len() as u64 > MAX_FILE_BYTES {
        return None;
    }
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    if value.get("format").and_then(|f| f.as_str()) != Some(FORMAT) {
        return None;
    }
    let file: File = serde_json::from_value(value).ok()?;
    let mut names = std::collections::HashSet::new();
    let valid = file.templates.len() <= MAX_TEMPLATES
        && file.templates.iter().all(|t| {
            let name = t.name.trim();
            !name.is_empty()
                && name.chars().count() <= MAX_NAME_CHARS
                && names.insert(name.to_lowercase())
                && t.panel.is_well_formed()
                && sortsize_core::criteria::from_json(&t.criteria.to_string()).is_ok()
        });
    valid.then_some(file.templates)
}

fn write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    fs::create_dir_all(parent)?;
    // Same-directory temporary file, replaced atomically as the preferences.
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    temporary.write_all(bytes)?;
    temporary.as_file().sync_all()?;
    temporary.persist(path).map_err(|e| e.error)?;
    #[cfg(unix)]
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}

/// The `bunny-criteria-v1` document of a valid panel; `None` without any
/// criterion.
pub(crate) fn criteria_document(
    query: &sortsize_core::analysis::SearchQuery,
) -> Option<serde_json::Value> {
    use sortsize_core::criteria;
    match criteria::from_search_query(query) {
        criteria::Expr::All(parts) if parts.is_empty() => None,
        expr => serde_json::from_str(&criteria::to_json(&expr)).ok(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search_criteria::{Combine, DateChoice, Field, KindChoice, PanelError, Row};

    fn panel() -> Panel {
        Panel {
            name: "rapport".into(),
            kind: KindChoice::File,
            date: DateChoice::Created,
            max_age_days: "30".into(),
            combine: Combine::Any,
            conditions: vec![
                Row {
                    field: Some(Field::Extensions),
                    value: "txt, md".into(),
                    ..Default::default()
                },
                Row {
                    group: Some(Combine::All),
                    except: true,
                    ..Default::default()
                },
                Row {
                    field: Some(Field::AccessedMinDays),
                    value: "7".into(),
                    nested: true,
                    ..Default::default()
                },
            ],
            ..Default::default()
        }
    }

    fn document(panel: &Panel) -> serde_json::Value {
        criteria_document(&panel.query().unwrap()).unwrap()
    }

    #[test]
    fn panel_round_trips_through_the_window_rows_and_builds_its_criteria() {
        let panel = panel();
        let rows: Vec<_> = panel.conditions.iter().map(Row::to_panel).collect();
        assert_eq!(
            rows.iter().map(Row::from_panel).collect::<Vec<_>>(),
            panel.conditions
        );
        assert_eq!(rows[1].combine, 0);
        assert!(rows[2].nested && rows[2].field == 11);
        let query = panel.query().unwrap();
        assert_eq!(query.name.as_deref(), Some("rapport"));
        let saved = document(&panel);
        assert_eq!(saved["format"], sortsize_core::criteria::FORMAT);
        assert_eq!(
            sortsize_core::criteria::from_json(&saved.to_string()).unwrap(),
            sortsize_core::criteria::from_search_query(&query)
        );
        // An empty panel has nothing to save; panel errors are those of a search.
        assert_eq!(criteria_document(&Panel::default().query().unwrap()), None);
        for (field, value, error) in [
            ("min", "x", PanelError::Bytes),
            ("range", "", PanelError::SizeRange),
            ("length", "x", PanelError::PathLength),
            ("age", "1.5", PanelError::Age),
        ] {
            let mut bad = Panel::default();
            match field {
                "min" => bad.min_bytes = value.into(),
                "range" => (bad.min_bytes, bad.max_bytes) = ("5".into(), "2".into()),
                "length" => bad.path_length = value.into(),
                _ => bad.min_age_days = value.into(),
            }
            assert_eq!(bad.query().err(), Some(error), "{field}");
        }
    }

    #[test]
    fn library_saves_replaces_removes_and_reopens() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("sortsize").join("search-templates-v1.json");
        let mut library = Library::open(path.clone());
        assert!(library.readable() && library.names().is_empty());
        let panel = panel();
        assert_eq!(
            library.save(" Rapports ", panel.clone(), document(&panel), false),
            Ok(0)
        );
        let other = Panel {
            name: "b".into(),
            ..Default::default()
        };
        assert_eq!(library.save("Autre", other.clone(), document(&other), false), Ok(1));
        // Same name, case aside: refused, then replaced in place.
        assert_eq!(
            library.save("rapports", other.clone(), document(&other), false),
            Err(Refusal::Exists(0))
        );
        assert_eq!(library.save("rapports", other.clone(), document(&other), true), Ok(0));
        assert_eq!(library.names(), ["rapports", "Autre"]);
        assert_eq!(library.save("  ", other.clone(), document(&other), false), Err(Refusal::EmptyName));
        let long = "x".repeat(MAX_NAME_CHARS + 1);
        assert_eq!(
            library.save(&long, other.clone(), document(&other), false),
            Err(Refusal::NameTooLong)
        );
        let reopened = Library::open(path.clone());
        assert_eq!(reopened.names(), ["rapports", "Autre"]);
        assert_eq!(reopened.get(0).unwrap().panel, other);
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains(FORMAT) && text.contains("bunny-criteria-v1"), "{text}");
        // The command line reads the same file with the shared reader (E09).
        let shared = sortsize_core::search_templates::read(&path).unwrap();
        assert_eq!(
            shared.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(),
            ["rapports", "Autre"]
        );
        assert_eq!(
            shared[0].criteria,
            sortsize_core::criteria::from_search_query(&other.query().unwrap())
        );
        library.remove(0).unwrap();
        assert_eq!(Library::open(path).names(), ["Autre"]);
        // At most fifty templates.
        for index in library.names().len()..MAX_TEMPLATES {
            library
                .save(&format!("t{index}"), other.clone(), document(&other), false)
                .unwrap();
        }
        assert_eq!(
            library.save("one more", other.clone(), document(&other), false),
            Err(Refusal::Full)
        );
    }

    #[test]
    fn unreadable_files_are_never_overwritten() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("search-templates-v1.json");
        let panel = panel();
        let good = serde_json::to_string(&File {
            format: FORMAT.into(),
            templates: vec![Template {
                name: "a".into(),
                panel: panel.clone(),
                criteria: document(&panel),
            }],
        })
        .unwrap();
        let unknown_field = good.replacen("\"name\":\"a\"", "\"name\":\"a\",\"colour\":1", 1);
        let unknown_criterion = good.replacen("\"accessed_min_days\"", "\"accessed_min_hours\"", 1);
        assert_ne!(unknown_criterion, good);
        let nested_first = serde_json::to_string(&File {
            format: FORMAT.into(),
            templates: vec![Template {
                name: "a".into(),
                panel: Panel {
                    conditions: vec![Row {
                        field: Some(Field::NameContains),
                        value: "x".into(),
                        nested: true,
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                criteria: document(&panel),
            }],
        })
        .unwrap();
        for text in [
            "not json".to_owned(),
            good.replace(FORMAT, "bunny-search-templates-v2"),
            unknown_field,
            unknown_criterion,
            nested_first,
            good.replace("bunny-criteria-v1", "bunny-criteria-v9"),
        ] {
            fs::write(&path, &text).unwrap();
            let mut library = Library::open(path.clone());
            assert!(!library.readable(), "{text}");
            assert!(library.names().is_empty());
            assert_eq!(
                library.save("b", panel.clone(), document(&panel), false),
                Err(Refusal::Unreadable)
            );
            assert_eq!(library.remove(0), Err(Refusal::Unreadable));
            assert_eq!(fs::read_to_string(&path).unwrap(), text);
        }
        fs::write(&path, &good).unwrap();
        assert_eq!(Library::open(path).names(), ["a"]);
    }
}
