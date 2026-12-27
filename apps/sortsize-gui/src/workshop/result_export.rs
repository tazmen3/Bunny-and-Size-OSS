//! Export complet des résultats de recherche et de doublons (E06, ADR 0100).
//!
//! Toutes les correspondances sont écrites, pas seulement la page affichée.
//! Le fichier est écrit à côté de la destination puis renommé : une erreur ou
//! une annulation ne laisse jamais de fichier tronqué sous le nom choisi.
//! Chemins natifs conservés : texte d'affichage, plus les unités brutes quand
//! le chemin n'est pas représentable en UTF-8 (même convention que la CLI).
use sortsize_core::{MetadataValue, NativeOwnerId, NativePath};
use sortsize_store::inventory::queries::duplicates::{Group, Member};
use sortsize_store::inventory::ordered::OwnerLabel;
use std::{
    io::{self, BufWriter, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::SystemTime,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Format {
    /// Pour un tableur : une ligne par résultat, séparateur virgule, UTF-8
    /// avec marque d'ordre, sans laquelle Excel lit mal les accents.
    Csv,
    /// Pour un traitement : en-tête, une ligne JSON par résultat, bilan.
    JsonLines,
    /// Classeur Excel (E05, ADR 0102) : tailles en nombres, en-tête figé,
    /// feuille « Export » avec le bilan.
    Xlsx,
}
impl Format {
    pub fn from_path(path: &Path) -> Self {
        match path
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("jsonl" | "json" | "ndjson") => Self::JsonLines,
            Some("xlsx") => Self::Xlsx,
            _ => Self::Csv,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Content {
    Search,
    Duplicates,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Outcome {
    Done {
        path: PathBuf,
        records: u64,
        complete: bool,
    },
    Failed(String),
}

/// Demande transmise au fil de travail qui détient les résultats.
pub(super) struct Request {
    pub token: i32,
    pub path: PathBuf,
    pub outcome: Arc<Mutex<Option<Outcome>>>,
}
impl Request {
    pub fn reply(&self, result: io::Result<(u64, bool)>) {
        *self.outcome.lock().unwrap() = Some(match result {
            Ok((records, complete)) => Outcome::Done {
                path: self.path.clone(),
                records,
                complete,
            },
            Err(error) => Outcome::Failed(error.to_string()),
        });
    }
}

use super::xlsx::Cell;

const SEARCH_COLUMNS: [&str; 12] = [
    "path",
    "path_raw_encoding",
    "path_raw_units_json",
    "kind",
    "logical_bytes",
    "allocated_bytes",
    "modified_utc",
    "created_utc",
    "accessed_utc",
    "owner_id",
    "owner_name",
    "windows_attributes",
];
const DUPLICATES_COLUMNS: [&str; 8] = [
    "group",
    "group_logical_bytes",
    "group_paths",
    "side",
    "path",
    "path_raw_encoding",
    "path_raw_units_json",
    "copy",
];

fn sheet_name() -> &'static str {
    tr!("Results")
}

/// Excel takes a CSV without this mark for the local 8-bit encoding.
const BOM: &str = "\u{feff}";
const SEARCH_CSV: &str = "path,path_raw_encoding,path_raw_units_json,kind,logical_bytes,allocated_bytes,modified_utc,created_utc,accessed_utc,owner_id,owner_name,windows_attributes\n";
const DUPLICATES_CSV: &str = "group,group_logical_bytes,group_paths,side,path,path_raw_encoding,path_raw_units_json,copy\n";

/// Recorded properties of one search result (RC4), as in the results table.
/// A value that is not known stays empty in a table and `null` in JSON.
#[derive(Clone, Copy, Debug)]
pub(super) struct Facts {
    pub logical: Option<u64>,
    pub allocated: MetadataValue<u64>,
    pub modified: MetadataValue<SystemTime>,
    pub created: MetadataValue<SystemTime>,
    pub accessed: MetadataValue<SystemTime>,
    pub owner: MetadataValue<NativeOwnerId>,
    pub attributes: Option<u32>,
}

fn known<T>(value: MetadataValue<T>) -> Option<T> {
    match value {
        MetadataValue::Known { value, .. } => Some(value),
        _ => None,
    }
}

pub(super) struct Writer {
    /// Names already resolved for the results table; an export never looks
    /// a name up by itself.
    owners: Vec<OwnerLabel>,
    stage: tempfile::NamedTempFile,
    out: BufWriter<std::fs::File>,
    format: Format,
    content: Content,
    records: u64,
    /// Internal identifier, shown number, logical bytes and paths of the
    /// current group.
    group: Option<(u64, u64, u64, u64)>,
    book: Option<super::xlsx::Book>,
}

impl Writer {
    /// `header` n'est écrit qu'en JSON Lines.
    pub fn create(
        destination: &Path,
        content: Content,
        header: serde_json::Value,
    ) -> io::Result<Self> {
        let parent = destination
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let stage = tempfile::Builder::new()
            .prefix(".bunny-export-")
            .tempfile_in(parent)?;
        let out = BufWriter::with_capacity(64 * 1024, stage.as_file().try_clone()?);
        let mut writer = Self {
            owners: Vec::new(),
            stage,
            out,
            format: Format::from_path(destination),
            content,
            records: 0,
            group: None,
            book: None,
        };
        match writer.format {
            Format::Xlsx => {
                let mut book = super::xlsx::Book::new(parent)?;
                let (headings, widths): (&[&str], &[f64]) = match content {
                    Content::Search => (&SEARCH_COLUMNS, &[
                            80.0, 14.0, 20.0, 10.0, 16.0, 16.0, 20.0, 20.0, 20.0, 24.0, 32.0,
                            22.0,
                        ]),
                    Content::Duplicates => (
                        &DUPLICATES_COLUMNS,
                        &[8.0, 16.0, 10.0, 6.0, 80.0, 14.0, 20.0, 12.0],
                    ),
                };
                book.table(sheet_name(), headings, widths)?;
                writer.book = Some(book);
            }
            Format::Csv => {
                writer.out.write_all(BOM.as_bytes())?;
                writer.out.write_all(match content {
                    Content::Search => SEARCH_CSV,
                    Content::Duplicates => DUPLICATES_CSV,
                }
                .as_bytes())?;
            }
            Format::JsonLines => writer.json(&header)?,
        }
        Ok(writer)
    }

    pub fn with_owner_names(mut self, owners: Vec<OwnerLabel>) -> Self {
        self.owners = owners;
        self
    }

    fn json(&mut self, value: &impl serde::Serialize) -> io::Result<()> {
        serde_json::to_writer(&mut self.out, value).map_err(io::Error::other)?;
        self.out.write_all(b"\n")
    }

    pub fn entry(
        &mut self,
        entry: u64,
        path: &Path,
        kind: &'static str,
        facts: Facts,
    ) -> io::Result<()> {
        debug_assert_eq!(self.content, Content::Search);
        let native = NativePath::from(path);
        let logical = facts.logical;
        let allocated = known(facts.allocated);
        let dates = [facts.modified, facts.created, facts.accessed].map(known);
        let owner = known(facts.owner);
        let owner_id = owner
            .and_then(sortsize_owner_resolution::owner_id_text)
            .unwrap_or_default();
        let owner_name = owner
            .and_then(|id| self.owners.iter().find(|name| name.owner == id))
            .map(|name| name.label.clone())
            .unwrap_or_default();
        let date = |value: Option<SystemTime>| {
            value.map_or_else(String::new, crate::date_label::sortable_utc)
        };
        let attributes = crate::detail_metrics::attribute_text(facts.attributes);
        let number = |value: Option<u64>| value.map_or_else(String::new, |n| n.to_string());
        match self.format {
            Format::Csv => {
                let (encoding, units) = raw(&native);
                let line = [
                    field(&native.display),
                    encoding.into(),
                    field(&units),
                    kind.into(),
                    number(logical),
                    number(allocated),
                    date(dates[0]),
                    date(dates[1]),
                    date(dates[2]),
                    field(&owner_id),
                    field(&owner_name),
                    attributes,
                ]
                .join(",");
                self.out.write_all(line.as_bytes())?;
                self.out.write_all(b"\n")?;
            }
            Format::Xlsx => {
                let (encoding, units) = raw(&native);
                let book = self.book.as_mut().expect("xlsx book");
                book.row(&[
                    Cell::Text(&native.display),
                    Cell::Text(encoding),
                    Cell::Text(&units),
                    Cell::Text(kind),
                    logical.map_or(Cell::Empty, Cell::Number),
                    allocated.map_or(Cell::Empty, Cell::Number),
                    Cell::Text(&date(dates[0])),
                    Cell::Text(&date(dates[1])),
                    Cell::Text(&date(dates[2])),
                    Cell::Text(&owner_id),
                    Cell::Text(&owner_name),
                    Cell::Text(&attributes),
                ])?;
            }
            Format::JsonLines => self.json(&serde_json::json!({
                "search_export_schema": 1,
                "record": "entry",
                "entry": entry.to_string(),
                "path": native,
                "kind": kind,
                "logical_bytes": logical.map(|n| n.to_string()),
                "allocated_bytes": allocated.map(|n| n.to_string()),
                "modified_unix_ns": dates[0].map(|t| crate::date_label::unix_ns(t).to_string()),
                "created_unix_ns": dates[1].map(|t| crate::date_label::unix_ns(t).to_string()),
                "accessed_unix_ns": dates[2].map(|t| crate::date_label::unix_ns(t).to_string()),
                "owner_id": owner.map(|_| &owner_id),
                "owner_name": (!owner_name.is_empty()).then_some(&owner_name),
                "windows_attributes": facts.attributes,
            }))?,
        }
        self.records += 1;
        Ok(())
    }

    /// `number` is the group's position in the export, 1, 2, 3…, the number
    /// shown in the « Group » column of the duplicate results (RC4, bilan 2).
    /// The CSV and Excel « group » column carries it. JSON Lines keeps the
    /// internal `id`, which its member records reference, and adds `number`.
    pub fn group(&mut self, group: &Group, number: u64) -> io::Result<()> {
        debug_assert_eq!(self.content, Content::Duplicates);
        self.group = Some((group.id, number, group.logical_bytes, group.paths));
        if self.format == Format::JsonLines {
            self.json(&serde_json::json!({
                "duplicates_schema": 1,
                "record": "group",
                "group": {
                    "id": group.id.to_string(),
                    "number": number.to_string(),
                    "logical_bytes": group.logical_bytes.to_string(),
                    "independent_members": group.independent_members.to_string(),
                    "paths": group.paths.to_string(),
                },
            }))?;
        }
        Ok(())
    }

    /// `copy` is the number of the copy in its group, as in the results table:
    /// paths with the same number are hardlinks of one file. JSON Lines keeps
    /// the internal `representative` of the verification records instead.
    pub fn member(&mut self, member: &Member, copy: u64) -> io::Result<()> {
        let (id, number, bytes, paths) = self
            .group
            .ok_or_else(|| io::Error::other("member before its group"))?;
        match self.format {
            Format::Csv => {
                let (encoding, units) = raw(&member.path);
                let line = [
                    number.to_string(),
                    bytes.to_string(),
                    paths.to_string(),
                    (u16::from(member.side) + 1).to_string(),
                    field(&member.path.display),
                    encoding.into(),
                    field(&units),
                    copy.to_string(),
                ]
                .join(",");
                self.out.write_all(line.as_bytes())?;
                self.out.write_all(b"\n")?;
            }
            Format::Xlsx => {
                let (encoding, units) = raw(&member.path);
                let book = self.book.as_mut().expect("xlsx book");
                book.row(&[
                    Cell::Number(number),
                    Cell::Number(bytes),
                    Cell::Number(paths),
                    Cell::Number(u64::from(member.side) + 1),
                    Cell::Text(&member.path.display),
                    Cell::Text(encoding),
                    Cell::Text(&units),
                    Cell::Number(copy),
                ])?;
            }
            Format::JsonLines => {
                let line = member
                    .json_record(id)
                    .map_err(|e| io::Error::other(e.to_string()))?;
                self.out.write_all(&line)?;
                self.out.write_all(b"\n")?;
            }
        }
        self.records += 1;
        Ok(())
    }

    /// Écrit le bilan (JSON Lines), puis publie le fichier sous son nom.
    pub fn finish(
        mut self,
        destination: &Path,
        complete: bool,
        mut trailer: serde_json::Value,
    ) -> io::Result<(u64, bool)> {
        if self.format == Format::JsonLines {
            trailer["records"] = self.records.to_string().into();
            trailer["complete"] = complete.into();
            self.json(&trailer)?;
        }
        self.out.flush()?;
        drop(self.out);
        if let Some(mut book) = self.book.take() {
            // The summary a JSON Lines trailer carries, on its own sheet.
            book.table(tr!("Export"), &[], &[28.0, 16.0])?;
            book.row(&[Cell::Text(tr!("Records")), Cell::Number(self.records)])?;
            book.row(&[
                Cell::Text(tr!("Complete")),
                Cell::Text(if complete { tr!("Yes") } else { tr!("No") }),
            ])?;
            book.row(&[
                Cell::Text(tr!("Truncated cells")),
                Cell::Number(book.truncated_cells),
            ])?;
            book.save(self.stage.path())?;
        }
        self.stage.as_file().sync_all()?;
        self.stage
            .persist(destination)
            .map_err(|error| error.error)?;
        Ok((self.records, complete))
    }
}

/// Champ CSV (RFC 4180) : guillemets si nécessaire. Un texte qui commence par
/// `=`, `+`, `-` ou `@` est préfixé d'une apostrophe pour qu'un tableur ne
/// l'exécute pas comme une formule.
fn field(text: &str) -> String {
    let text = if text.starts_with(['=', '+', '-', '@']) {
        format!("'{text}")
    } else {
        text.to_owned()
    };
    if text.contains([',', '"', '\n', '\r']) || text.starts_with(' ') || text.ends_with(' ') {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text
    }
}

/// Unités brutes d'un chemin non UTF-8, sinon deux champs vides.
fn raw(path: &NativePath) -> (&'static str, String) {
    match &path.raw {
        Some(sortsize_core::RawPath::UnixBytes(bytes)) => (
            "unix_bytes",
            serde_json::to_string(bytes).unwrap_or_default(),
        ),
        Some(sortsize_core::RawPath::WindowsUtf16(units)) => (
            "windows_utf16",
            serde_json::to_string(units).unwrap_or_default(),
        ),
        None => ("", String::new()),
    }
}

pub(super) fn kind_name(kind: sortsize_store::inventory::Kind) -> &'static str {
    use sortsize_store::inventory::Kind;
    match kind {
        Kind::File => "file",
        Kind::Directory => "directory",
        Kind::Symlink => "symlink",
        Kind::Special => "special",
        _ => "unknown",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn size(logical: Option<u64>) -> Facts {
        Facts {
            logical,
            allocated: MetadataValue::Unknown,
            modified: MetadataValue::NotCollected,
            created: MetadataValue::NotCollected,
            accessed: MetadataValue::AccessDenied,
            owner: MetadataValue::Unsupported,
            attributes: None,
        }
    }

    /// RC4 (bilan 12): the export carries the columns of the results table,
    /// and leaves unknown values empty instead of writing zero.
    #[test]
    fn search_export_carries_the_columns_of_the_results_table() {
        fn exact<T>(value: T) -> MetadataValue<T> {
            MetadataValue::Known {
                value,
                accuracy: sortsize_core::ValueAccuracy::Exact,
            }
        }
        let at = |s| std::time::UNIX_EPOCH + std::time::Duration::from_secs(s);
        let owner = NativeOwnerId::UnixUid(1000);
        let facts = Facts {
            logical: Some(12),
            allocated: exact(4096),
            modified: exact(at(951_782_400)),
            created: exact(at(0)),
            accessed: exact(std::time::UNIX_EPOCH - std::time::Duration::from_nanos(100)),
            owner: exact(owner),
            attributes: Some(0x21),
        };
        let t = tempfile::tempdir().unwrap();
        for name in ["r.csv", "r.jsonl", "r.xlsx"] {
            let destination = t.path().join(name);
            let mut w = Writer::create(&destination, Content::Search, serde_json::json!({}))
                .unwrap()
                .with_owner_names(vec![OwnerLabel {
                    owner,
                    label: "=nom, prénom".into(),
                }]);
            w.entry(1, Path::new("/x/a"), "file", facts).unwrap();
            w.entry(2, Path::new("/x/b"), "file", size(None)).unwrap();
            w.finish(&destination, true, serde_json::json!({})).unwrap();
            if name.ends_with(".xlsx") {
                continue;
            }
            let text = std::fs::read_to_string(&destination).unwrap();
            assert_eq!(text.starts_with(BOM), name.ends_with(".csv"), "{name}");
            let lines: Vec<_> = text.trim_start_matches(BOM).lines().collect();
            if name.ends_with(".csv") {
                assert_eq!(lines[0], SEARCH_COLUMNS.join(","));
                assert_eq!(
                    lines[1],
                    "/x/a,,,file,12,4096,2000-02-29 00:00:00,1970-01-01 00:00:00,\
                     1969-12-31 23:59:59,1000,\"'=nom, prénom\",RA  0x00000021"
                );
                assert_eq!(lines[2], "/x/b,,,file,,,,,,,,");
            } else {
                let first: serde_json::Value = serde_json::from_str(lines[1]).unwrap();
                assert_eq!(first["allocated_bytes"], "4096");
                assert_eq!(first["modified_unix_ns"], "951782400000000000");
                assert_eq!(first["accessed_unix_ns"], "-100");
                assert_eq!(first["owner_id"], "1000");
                assert_eq!(first["owner_name"], "=nom, prénom");
                assert_eq!(first["windows_attributes"], 0x21);
                let second: serde_json::Value = serde_json::from_str(lines[2]).unwrap();
                for key in ["allocated_bytes", "modified_unix_ns", "owner_id", "owner_name"] {
                    assert!(second[key].is_null(), "{key}");
                }
            }
        }
    }

    #[test]
    fn csv_fields_are_quoted_and_formulas_neutralised() {
        assert_eq!(field("/a/b"), "/a/b");
        assert_eq!(field("/a,b"), "\"/a,b\"");
        assert_eq!(field("/a\"b"), "\"/a\"\"b\"");
        assert_eq!(field("=SUM(A1)"), "'=SUM(A1)");
        assert_eq!(field("-x,y"), "\"'-x,y\"");
    }

    #[test]
    fn search_export_is_atomic_and_both_formats_carry_every_row() {
        let t = tempfile::tempdir().unwrap();
        for (name, lines) in [("r.csv", 3), ("r.jsonl", 4)] {
            let destination = t.path().join(name);
            let mut w = Writer::create(
                &destination,
                Content::Search,
                serde_json::json!({"search_export_schema": 1, "record": "header"}),
            )
            .unwrap();
            w.entry(1, Path::new("/x/a,b.txt"), "file", size(Some(12))).unwrap();
            w.entry(2, Path::new("/x/dir"), "directory", size(None)).unwrap();
            assert!(!destination.exists(), "nothing published before finish");
            let (records, complete) = w
                .finish(
                    &destination,
                    true,
                    serde_json::json!({"search_export_schema": 1, "record": "end"}),
                )
                .unwrap();
            assert_eq!((records, complete), (2, true));
            let text = std::fs::read_to_string(&destination).unwrap();
            assert_eq!(text.lines().count(), lines, "{name}");
            assert!(text.contains("a,b.txt"));
            if name.ends_with(".csv") {
                assert!(text.starts_with(&format!("{BOM}{SEARCH_CSV}")));
                assert!(text.contains("\"/x/a,b.txt\",,,file,12,,,,,,,\n"));
                assert!(text.contains("/x/dir,,,directory,,,,,,,,\n"));
            } else {
                let last: serde_json::Value =
                    serde_json::from_str(text.lines().last().unwrap()).unwrap();
                assert_eq!(last["records"], "2");
                assert_eq!(last["complete"], true);
            }
        }
        let leftovers = std::fs::read_dir(t.path())
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".bunny-export-")
            })
            .count();
        assert_eq!(leftovers, 0);
    }

    #[test]
    fn duplicate_columns_are_the_same_in_csv_and_excel() {
        assert_eq!(DUPLICATES_CSV, format!("{}\n", DUPLICATES_COLUMNS.join(",")));
        assert_eq!(DUPLICATES_COLUMNS.last(), Some(&"copy"));
    }

    #[test]
    fn xlsx_export_is_a_workbook_published_atomically() {
        let t = tempfile::tempdir().unwrap();
        let destination = t.path().join("r.xlsx");
        assert_eq!(Format::from_path(&destination), Format::Xlsx);
        let mut w =
            Writer::create(&destination, Content::Search, serde_json::Value::Null).unwrap();
        w.entry(1, Path::new("/x/=a.txt"), "file", size(Some(12))).unwrap();
        w.entry(2, Path::new("/x/dir"), "directory", size(None)).unwrap();
        assert!(!destination.exists());
        let (records, complete) = w
            .finish(&destination, false, serde_json::Value::Null)
            .unwrap();
        assert_eq!((records, complete), (2, false));
        assert_eq!(&std::fs::read(&destination).unwrap()[..2], b"PK");
        let names: Vec<_> = std::fs::read_dir(t.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(names, ["r.xlsx"], "no stage or spool left");
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_paths_keep_their_raw_units() {
        use std::os::unix::ffi::OsStrExt;
        let t = tempfile::tempdir().unwrap();
        let destination = t.path().join("r.csv");
        let mut w =
            Writer::create(&destination, Content::Search, serde_json::Value::Null).unwrap();
        let path = Path::new(std::ffi::OsStr::from_bytes(b"/x/\xff"));
        w.entry(1, path, "file", size(Some(1))).unwrap();
        w.finish(&destination, true, serde_json::Value::Null).unwrap();
        let text = std::fs::read_to_string(&destination).unwrap();
        assert!(text.contains(",unix_bytes,\"[47,120,47,255]\",file,1"));
    }
}
