//! Android document inventories. Provider IDs remain opaque; the SQLite index
//! belongs to the application, never to the selected document tree.

use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use serde_json::{Value, json};
use sortsize_core::inventory_contract::ScopeCoverage;
use std::fmt;
use std::io::{self, Write};
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub(crate) const PAGE_SIZE: usize = 100;
const BATCH_SIZE: usize = 1024;
const PAGE_FETCH: i64 = PAGE_SIZE as i64 + 1;
const SCHEMA_VERSION: i64 = 1;
const APPLICATION_ID: i64 = 0x42554e59;

type Result<T> = std::result::Result<T, InventoryError>;

#[derive(Debug)]
pub(crate) enum InventoryError {
    Database(rusqlite::Error),
    Io(io::Error),
    Json(serde_json::Error),
    Invalid(&'static str),
    Missing(&'static str),
    IncompatibleSources,
}

impl fmt::Display for InventoryError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Database(error) => error.fmt(out),
            Self::Io(error) => error.fmt(out),
            Self::Json(error) => error.fmt(out),
            Self::Invalid(message) | Self::Missing(message) => out.write_str(message),
            Self::IncompatibleSources => {
                out.write_str("Les inventaires doivent couvrir la même source.")
            }
        }
    }
}

impl std::error::Error for InventoryError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Database(error) => Some(error),
            Self::Io(error) => Some(error),
            Self::Json(error) => Some(error),
            _ => None,
        }
    }
}

impl From<rusqlite::Error> for InventoryError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Database(error)
    }
}

impl From<io::Error> for InventoryError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<serde_json::Error> for InventoryError {
    fn from(error: serde_json::Error) -> Self {
        Self::Json(error)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Entry {
    pub document_id: String,
    pub parent_id: Option<String>,
    pub name: String,
    pub directory: bool,
    pub bytes: Option<u64>,
    pub modified_ms: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Totals {
    pub files: u64,
    pub directories: u64,
    pub known_bytes: u128,
    pub unknown_sizes: u64,
    pub unreadable_directories: u64,
    pub skipped_aliases: u64,
}

impl Totals {
    pub(crate) fn coverage(self) -> ScopeCoverage {
        if self.unknown_sizes == 0 && self.listings_complete() {
            ScopeCoverage::Complete
        } else {
            ScopeCoverage::Partial
        }
    }

    fn listings_complete(self) -> bool {
        self.unreadable_directories == 0 && self.skipped_aliases == 0
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Measure {
    pub id: i64,
    pub source_key: String,
    pub root_id: String,
    pub label: String,
    pub saved_at_ms: i64,
    pub totals: Totals,
    pub kept: bool,
}

pub(crate) struct Page<T> {
    pub rows: Vec<T>,
    pub has_more: bool,
}

/// One page of a criteria search, with the counts of the whole inventory.
#[derive(Debug, Default)]
pub(crate) struct CriteriaPage {
    pub rows: Vec<Entry>,
    pub has_more: bool,
    pub matches: u64,
    /// Documents whose result stays unknown (size or date missing).
    pub unknown: u64,
}

pub(crate) enum Query<'a> {
    Children(&'a str),
    Largest,
    Search(&'a str),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Category {
    pub extension: String,
    pub files: u64,
    pub known_bytes: u128,
    pub unknown_sizes: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Comparison {
    pub before: Measure,
    pub after: Measure,
    pub added_files: u64,
    pub removed_files: u64,
    pub changed_files: u64,
    pub uncertain_files: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct DuplicateGroup {
    pub reference_id: String,
    pub bytes: u64,
    pub files: u64,
}

pub(crate) struct Inventory {
    db: Connection,
}

const MEASURE_COLUMNS: &str = "id, source_key, root_id, label, sealed_at, files, directories,
    known_bytes, unknown_sizes, unreadable_directories, skipped_aliases, kept";
const ENTRY_COLUMNS: &str = "document_id, parent_id, name, directory, bytes, modified_ms";
const DUPLICATE_CANDIDATES: &str = "FROM entries e WHERE e.measure_id=?1 AND e.directory=0
    AND e.bytes IS NOT NULL AND EXISTS (SELECT 1 FROM entries f WHERE f.measure_id=e.measure_id
         AND f.directory=0 AND f.bytes=e.bytes AND f.sequence!=e.sequence)";

impl Inventory {
    pub(crate) fn open(path: &Path) -> Result<Self> {
        let mut db = Connection::open(path)?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.execute_batch(
            "PRAGMA foreign_keys=ON; PRAGMA trusted_schema=OFF;
            PRAGMA cache_size=-4096; PRAGMA mmap_size=0; PRAGMA temp_store=FILE;
            PRAGMA synchronous=FULL;",
        )?;
        let initialized = {
            let tx = db.transaction()?;
            let initialized = has_schema(&tx)?;
            tx.commit()?;
            initialized
        };
        if !initialized {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if !has_schema(&tx)? {
                let tables: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM sqlite_schema WHERE name NOT GLOB 'sqlite_*'",
                    [],
                    |row| row.get(0),
                )?;
                if tables != 0 {
                    return Err(InventoryError::Invalid(
                        "Ce fichier n’est pas un inventaire Android.",
                    ));
                }
                tx.execute_batch(SCHEMA)?;
                tx.pragma_update(None, "application_id", APPLICATION_ID)?;
                tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
            }
            tx.commit()?;
        }
        // Queries on saved measures can run while a new candidate is acquired.
        let journal: String = db.pragma_query_value(None, "journal_mode", |r| r.get(0))?;
        if journal == "delete" {
            db.pragma_update(None, "journal_mode", "WAL")?;
        }
        Ok(Self { db })
    }

    pub(crate) fn begin(&self, source_key: &str, root_id: &str, label: &str) -> Result<i64> {
        let tx = self.db.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO measures(source_key, root_id, label) VALUES(?1, ?2, ?3)",
            params![source_key, root_id, label],
        )?;
        let id = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO entries(measure_id, document_id, name, name_fold, directory, listing)
             VALUES(?1, ?2, ?3, ?4, 1, 0)",
            params![id, root_id, label, label.to_lowercase()],
        )?;
        tx.commit()?;
        Ok(id)
    }

    /// The first unread folder after a sequence number, with its own number.
    /// Folders are found in increasing order: following the last number given
    /// returns each folder once, even while earlier ones are still being read.
    pub(crate) fn next_directory(&self, id: i64, after: i64) -> Result<Option<(i64, String)>> {
        ensure_writing(&self.db, id)?;
        Ok(self
            .db
            .query_row(
                "SELECT sequence, document_id FROM entries
                 WHERE measure_id=?1 AND listing=0 AND sequence>?2 ORDER BY sequence LIMIT 1",
                [id, after],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?)
    }

    /// Add a slice from one directory listing. The same opaque document may be
    /// exposed through more than one parent. Keep its first occurrence, record
    /// the skipped alias, and avoid descent through it again.
    pub(crate) fn add_entries(&self, id: i64, entries: &[Entry]) -> Result<()> {
        if entries.len() > BATCH_SIZE {
            return Err(InventoryError::Invalid(
                "Le lot d’inventaire dépasse la limite de lecture.",
            ));
        }
        let Some(first) = entries.first() else {
            return Ok(());
        };
        let parent = first.parent_id.as_deref().ok_or(InventoryError::Invalid(
            "Un document doit appartenir à un dossier de l’inventaire.",
        ))?;
        let tx = self.db.unchecked_transaction()?;
        ensure_writing(&tx, id)?;
        let parent_pending: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM entries WHERE measure_id=?1 AND document_id=?2 AND listing=0)",
            params![id, parent],
            |row| row.get(0),
        )?;
        if !parent_pending {
            return Err(InventoryError::Invalid(
                "La lecture de ce dossier est terminée ou indisponible.",
            ));
        }
        let mut aliases = 0i64;
        {
            let mut add = tx.prepare(
                "INSERT INTO entries(measure_id, document_id, parent_id, name, name_fold,
                     directory, listing, bytes, modified_ms, extension)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT(measure_id, document_id) DO NOTHING",
            )?;
            for entry in entries {
                if entry.parent_id.as_deref() != Some(parent) {
                    return Err(InventoryError::Invalid(
                        "Un lot doit contenir les enfants d’un seul dossier.",
                    ));
                }
                let bytes = entry
                    .bytes
                    .filter(|_| !entry.directory)
                    .map(u64::to_be_bytes);
                let extension = if entry.directory {
                    String::new()
                } else {
                    extension(&entry.name)
                };
                let listing = if entry.directory { 0 } else { 1 };
                if add.execute(params![
                    id,
                    entry.document_id,
                    parent,
                    entry.name,
                    entry.name.to_lowercase(),
                    entry.directory,
                    listing,
                    bytes,
                    entry.modified_ms,
                    extension
                ])? == 0
                {
                    aliases += 1;
                }
            }
        }
        if aliases > 0 {
            tx.execute(
                "UPDATE entries SET aliases=aliases+?3 WHERE measure_id=?1 AND document_id=?2",
                params![id, parent, aliases],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn complete_directory(
        &self,
        id: i64,
        document_id: &str,
        readable: bool,
    ) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        ensure_writing(&tx, id)?;
        let listing = if readable { 1 } else { 2 };
        if tx.execute(
            "UPDATE entries SET listing=?3 WHERE measure_id=?1 AND document_id=?2 AND listing=0",
            params![id, document_id, listing],
        )? != 1
        {
            return Err(InventoryError::Missing("Lecture de dossier introuvable."));
        }
        tx.commit()?;
        Ok(())
    }

    #[cfg(test)]
    fn finish(&self, id: i64) -> Result<Measure> {
        self.finish_cancellable(id, || false)
    }

    pub(crate) fn finish_cancellable(
        &self,
        id: i64,
        cancelled: impl Fn() -> bool,
    ) -> Result<Measure> {
        check_cancelled(&cancelled)?;
        let tx = rusqlite::Transaction::new_unchecked(&self.db, TransactionBehavior::Immediate)?;
        ensure_writing(&tx, id)?;
        let (directories, unreadable_directories, skipped_aliases, pending) = tx.query_row(
            "SELECT COUNT(*), COALESCE(SUM(listing=2), 0), COALESCE(SUM(aliases), 0),
                    COALESCE(SUM(listing=0), 0)
             FROM entries WHERE measure_id=?1 AND directory=1",
            [id],
            |r| {
                Ok((
                    read_count(r, 0)?,
                    read_count(r, 1)?,
                    read_count(r, 2)?,
                    read_count(r, 3)?,
                ))
            },
        )?;
        if pending != 0 {
            return Err(InventoryError::Invalid("Des dossiers restent à analyser."));
        }
        let totals = project_categories(&tx, id, &cancelled)?;
        project_directories(&tx, id, &cancelled)?;
        check_cancelled(&cancelled)?;
        let time = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let sealed_at = i64::try_from(time).unwrap_or(i64::MAX);
        tx.execute(
            "UPDATE measures SET sealed_at=?2, files=?3, directories=?4, known_bytes=?5,
                 unknown_sizes=?6, unreadable_directories=?7, skipped_aliases=?8 WHERE id=?1",
            params![
                id,
                sealed_at,
                sql_count(totals.files)?,
                sql_count(directories)?,
                totals.known_bytes.to_be_bytes(),
                sql_count(totals.unknown_sizes)?,
                sql_count(unreadable_directories)?,
                sql_count(skipped_aliases)?
            ],
        )?;
        tx.commit()?;
        self.measure(id)
    }

    /// Whether a measure is still waiting for its end.
    pub(crate) fn is_unfinished(&self, id: i64) -> Result<bool> {
        Ok(self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM measures WHERE id=?1 AND sealed_at IS NULL)",
            [id],
            |row| row.get(0),
        )?)
    }

    /// The documents found so far, without the root folder.
    pub(crate) fn found(&self, id: i64) -> Result<u64> {
        Ok(self.db.query_row(
            "SELECT COUNT(*) FROM entries WHERE measure_id=?1 AND parent_id IS NOT NULL",
            [id],
            |row| read_count(row, 0),
        )?)
    }

    /// Prepare a cancelled measure for the rest of its folders.
    ///
    /// A folder whose listing was cut short is read again from its start: what
    /// it had already given is forgotten, with everything found below it.
    pub(crate) fn resume(&self, id: i64) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        ensure_writing(&tx, id)?;
        tx.execute(
            "WITH RECURSIVE partial(document_id) AS (
                 SELECT child.document_id FROM entries folder
                 JOIN entries child ON child.measure_id=folder.measure_id
                      AND child.parent_id=folder.document_id
                 WHERE folder.measure_id=?1 AND folder.listing=0
                 UNION
                 SELECT child.document_id FROM partial
                 JOIN entries child ON child.measure_id=?1
                      AND child.parent_id=partial.document_id)
             DELETE FROM entries WHERE measure_id=?1
                 AND document_id IN (SELECT document_id FROM partial)",
            [id],
        )?;
        tx.execute(
            "UPDATE entries SET aliases=0 WHERE measure_id=?1 AND listing=0",
            [id],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn abort(&self, id: i64) -> Result<()> {
        self.db.execute(
            "DELETE FROM measures WHERE id=?1 AND sealed_at IS NULL",
            [id],
        )?;
        Ok(())
    }

    pub(crate) fn save(&self, id: i64) -> Result<()> {
        if self.db.execute(
            "UPDATE measures SET kept=1 WHERE id=?1 AND sealed_at IS NOT NULL",
            [id],
        )? != 1
        {
            return Err(InventoryError::Missing("Inventaire terminé introuvable."));
        }
        Ok(())
    }

    pub(crate) fn discard_unkept(&self, id: i64) -> Result<()> {
        self.db
            .execute("DELETE FROM measures WHERE id=?1 AND kept=0", [id])?;
        Ok(())
    }

    /// Call once at startup, before acquisition workers are admitted.
    pub(crate) fn cleanup_unkept(&self) -> Result<()> {
        self.db.execute("DELETE FROM measures WHERE kept=0", [])?;
        Ok(())
    }

    pub(crate) fn measure(&self, id: i64) -> Result<Measure> {
        let sql =
            format!("SELECT {MEASURE_COLUMNS} FROM measures WHERE id=?1 AND sealed_at IS NOT NULL");
        self.db
            .query_row(&sql, [id], read_measure)
            .optional()?
            .ok_or(InventoryError::Missing("Inventaire terminé introuvable."))
    }

    pub(crate) fn history(&self, page: usize) -> Result<Page<Measure>> {
        let sql = format!(
            "SELECT {MEASURE_COLUMNS} FROM measures WHERE kept=1 AND sealed_at IS NOT NULL
            ORDER BY sealed_at DESC, id DESC LIMIT ?1 OFFSET ?2"
        );
        self.page(&sql, params![PAGE_FETCH, offset(page)?], read_measure)
    }

    pub(crate) fn query(&self, id: i64, query: Query<'_>, page: usize) -> Result<Page<Entry>> {
        ensure_sealed(&self.db, id)?;
        let offset = offset(page)?;
        match query {
            Query::Children(parent) => {
                let sql = format!(
                    "SELECT {ENTRY_COLUMNS} FROM entries WHERE measure_id=?1 AND parent_id=?2
                      ORDER BY directory DESC, name_fold, name, document_id LIMIT ?3 OFFSET ?4"
                );
                self.page(&sql, params![id, parent, PAGE_FETCH, offset], read_entry)
            }
            Query::Largest => {
                let sql = format!(
                    "SELECT {ENTRY_COLUMNS} FROM entries WHERE measure_id=?1 AND directory=0
                    ORDER BY bytes DESC, document_id DESC LIMIT ?2 OFFSET ?3"
                );
                self.page(&sql, params![id, PAGE_FETCH, offset], read_entry)
            }
            Query::Search(name) => {
                let sql = format!("SELECT {ENTRY_COLUMNS} FROM entries WHERE measure_id=?1 AND parent_id IS NOT NULL
                    AND instr(name_fold, ?2)>0 ORDER BY name_fold, name, document_id LIMIT ?3 OFFSET ?4");
                self.page(
                    &sql,
                    params![id, name.to_lowercase(), PAGE_FETCH, offset],
                    read_entry,
                )
            }
        }
    }

    /// Search on the common criteria model (ADR 0096, tranche 4b): every
    /// document but the root is judged in three values, in name order. The
    /// page holds the matches only; documents whose result stays unknown
    /// are counted, never shown as non-matches. One bounded pass per page.
    pub(crate) fn search_criteria(
        &self,
        id: i64,
        prepared: &sortsize_core::criteria::Prepared,
        page: usize,
    ) -> Result<CriteriaPage> {
        use sortsize_core::criteria::Truth;
        ensure_sealed(&self.db, id)?;
        let skip = page
            .checked_mul(PAGE_SIZE)
            .ok_or(InventoryError::Invalid("Numéro de page hors limites."))?;
        // A complete measure leaves no size unknown and no listing partial:
        // every folder total is then exact, not only a lower bound.
        let exact = self.measure(id)?.totals.coverage() == ScopeCoverage::Complete;
        let mut statement = self.db.prepare(&format!(
            "SELECT {ENTRY_COLUMNS}, subtree_bytes FROM entries WHERE measure_id=?1
             AND parent_id IS NOT NULL ORDER BY name_fold, name, document_id"
        ))?;
        let mut rows = statement.query([id])?;
        let mut result = CriteriaPage::default();
        let mut matched = 0usize;
        while let Some(row) = rows.next()? {
            let entry = read_entry(row)?;
            let subtree = row.get::<_, Option<[u8; 16]>>(6)?.map(u128::from_be_bytes);
            match crate::tablet_criteria::evaluate(
                prepared,
                &entry.name,
                entry.directory,
                entry.bytes,
                subtree.map(|bytes| (bytes, exact)),
                entry.modified_ms,
            ) {
                Truth::True => {
                    if matched >= skip {
                        if result.rows.len() < PAGE_SIZE {
                            result.rows.push(entry);
                        } else {
                            result.has_more = true;
                        }
                    }
                    matched += 1;
                }
                Truth::False => {}
                Truth::Unknown(_) => result.unknown += 1,
            }
        }
        result.matches = matched as u64;
        Ok(result)
    }

    pub(crate) fn entry(&self, id: i64, document_id: &str) -> Result<Entry> {
        ensure_sealed(&self.db, id)?;
        let sql =
            format!("SELECT {ENTRY_COLUMNS} FROM entries WHERE measure_id=?1 AND document_id=?2");
        self.db
            .query_row(&sql, params![id, document_id], read_entry)
            .optional()?
            .ok_or(InventoryError::Missing(
                "Document introuvable dans l’inventaire.",
            ))
    }

    pub(crate) fn directory_bytes(&self, id: i64, document_id: &str) -> Result<u128> {
        ensure_sealed(&self.db, id)?;
        self.db.query_row(
            "SELECT subtree_bytes FROM entries WHERE measure_id=?1 AND document_id=?2 AND directory=1",
            params![id, document_id],
            |r| Ok(u128::from_be_bytes(r.get(0)?)),
        ).optional()?.ok_or(InventoryError::Missing("Dossier introuvable dans l’inventaire."))
    }

    pub(crate) fn statistics(&self, id: i64, page: usize) -> Result<Page<Category>> {
        ensure_sealed(&self.db, id)?;
        self.page("SELECT extension, files, known_bytes, unknown_sizes FROM categories WHERE measure_id=?1
                 ORDER BY known_bytes DESC, extension LIMIT ?2 OFFSET ?3",
            params![id, PAGE_FETCH, offset(page)?],
            |r| Ok(Category { extension: r.get(0)?, files: read_count(r, 1)?,
                known_bytes: u128::from_be_bytes(r.get(2)?), unknown_sizes: read_count(r, 3)? }))
    }

    /// Write one committed Android document observation per JSON line.
    /// The footer is produced only after every row was written successfully.
    pub(crate) fn export_jsonl(
        &self,
        id: i64,
        mut writer: impl Write,
        mut cancelled: impl FnMut() -> bool,
    ) -> Result<()> {
        check_cancelled(&mut cancelled)?;
        let export = self.db.unchecked_transaction()?;
        let measure = self.measure(id)?;
        let scope = || {
            json!({
                "provider": "android-saf",
                "label": measure.label,
                "root_document_id": measure.root_id,
            })
        };
        let totals = || {
            json!({
                "files": measure.totals.files.to_string(),
                "directories": measure.totals.directories.to_string(),
                "known_logical_bytes": measure.totals.known_bytes.to_string(),
                "unknown_sizes": measure.totals.unknown_sizes.to_string(),
                "incomplete_directory_listings": measure.totals.unreadable_directories.to_string(),
                "skipped_aliases": measure.totals.skipped_aliases.to_string(),
            })
        };
        let coverage = if measure.totals.coverage() == ScopeCoverage::Complete {
            "complete"
        } else {
            "partial"
        };
        write_jsonl(
            &mut writer,
            json!({
                "record": "header",
                "format": "bunny-and-size-android-inventory-jsonl",
                "version": 1,
                "scope": scope(),
                "measured_at_unix_ms": measure.saved_at_ms,
                "coverage": coverage,
                "totals": totals(),
            }),
        )?;
        let mut count = 0u64;
        {
            let sql = format!(
                "SELECT {ENTRY_COLUMNS}, subtree_bytes, listing, aliases
                FROM entries WHERE measure_id=?1 ORDER BY sequence"
            );
            let mut statement = export.prepare(&sql)?;
            let mut rows = statement.query([id])?;
            while let Some(row) = rows.next()? {
                check_cancelled(&mut cancelled)?;
                let entry = read_entry(row)?;
                let summary = row.get::<_, Option<[u8; 16]>>(6)?.map(u128::from_be_bytes);
                let listing = if entry.directory {
                    Some(if row.get::<_, i64>(7)? == 1 {
                        "complete"
                    } else {
                        "partial"
                    })
                } else {
                    None
                };
                write_jsonl(
                    &mut writer,
                    json!({
                        "record": "entry",
                        "document_id": entry.document_id,
                        "parent_document_id": entry.parent_id,
                        "name": entry.name,
                        "kind": if entry.directory { "directory" } else { "file" },
                        "logical_bytes": entry.bytes.map(|bytes| bytes.to_string()),
                        "known_subtree_bytes": summary.map(|bytes| bytes.to_string()),
                        "modified_unix_ms": entry.modified_ms,
                        "listing": listing,
                        "skipped_direct_aliases": read_count(row, 8)?.to_string(),
                    }),
                )?;
                count += 1;
            }
        }
        check_cancelled(&mut cancelled)?;
        export.commit()?;
        write_jsonl(
            &mut writer,
            json!({
                "record": "footer",
                "scope": scope(),
                "coverage": coverage,
                "entries": count.to_string(),
                "totals": totals(),
            }),
        )?;
        writer.flush()?;
        Ok(())
    }

    pub(crate) fn compare(&self, before: i64, after: i64) -> Result<Comparison> {
        let before = self.measure(before)?;
        let after = self.measure(after)?;
        if before.source_key != after.source_key || before.root_id != after.root_id {
            return Err(InventoryError::IncompatibleSources);
        }
        let observed_added = missing_files(&self.db, after.id, before.id)?;
        let observed_removed = missing_files(&self.db, before.id, after.id)?;
        let (changed_files, uncertain_metadata) = self.db.query_row(
            "SELECT COALESCE(SUM(changed),0), COALESCE(SUM(NOT changed AND uncertain),0) FROM (
                 SELECT a.name!=b.name OR a.parent_id IS NOT b.parent_id OR
                     (a.bytes IS NOT NULL AND b.bytes IS NOT NULL AND a.bytes!=b.bytes) OR
                     (a.modified_ms IS NOT NULL AND b.modified_ms IS NOT NULL AND a.modified_ms!=b.modified_ms)
                     AS changed,
                     a.bytes IS NULL OR b.bytes IS NULL OR a.modified_ms IS NULL OR b.modified_ms IS NULL AS uncertain
                 FROM entries a JOIN entries b ON b.document_id=a.document_id AND b.measure_id=?2
                 WHERE a.measure_id=?1 AND a.directory=0 AND b.directory=0
             )",
            params![before.id, after.id],
            |r| Ok((read_count(r, 0)?, read_count(r, 1)?)),
        )?;
        let added_files = if before.totals.listings_complete() {
            observed_added
        } else {
            0
        };
        let removed_files = if after.totals.listings_complete() {
            observed_removed
        } else {
            0
        };
        Ok(Comparison {
            before,
            after,
            added_files,
            removed_files,
            changed_files,
            uncertain_files: uncertain_metadata
                + (observed_added - added_files)
                + (observed_removed - removed_files),
        })
    }

    pub(crate) fn reset_verification(&self, id: i64) -> Result<()> {
        ensure_sealed(&self.db, id)?;
        self.db.execute(
            "UPDATE entries SET digest=NULL, duplicate_reference=NULL WHERE measure_id=?1
                 AND (digest IS NOT NULL OR duplicate_reference IS NOT NULL)",
            [id],
        )?;
        Ok(())
    }

    pub(crate) fn duplicate_candidates(&self, id: i64, page: usize) -> Result<Page<Entry>> {
        ensure_sealed(&self.db, id)?;
        let sql = format!(
            "SELECT {ENTRY_COLUMNS} {DUPLICATE_CANDIDATES}
            ORDER BY bytes, document_id LIMIT ?2 OFFSET ?3"
        );
        self.page(&sql, params![id, PAGE_FETCH, offset(page)?], read_entry)
    }

    /// Walk candidates without revisiting earlier rows in a large same-size
    /// bucket. Advance with the last row even if it could not be verified.
    pub(crate) fn duplicate_candidates_after(
        &self,
        id: i64,
        last: Option<&Entry>,
    ) -> Result<Page<Entry>> {
        let Some(last) = last else {
            return self.duplicate_candidates(id, 0);
        };
        ensure_sealed(&self.db, id)?;
        let bytes = last.bytes.ok_or(InventoryError::Invalid(
            "Le document n’a pas de taille connue.",
        ))?;
        let sql = format!(
            "SELECT {ENTRY_COLUMNS} {DUPLICATE_CANDIDATES}
            AND (e.bytes, e.document_id) > (?2, ?3) ORDER BY bytes, document_id LIMIT ?4"
        );
        self.page(
            &sql,
            params![id, bytes.to_be_bytes(), last.document_id, PAGE_FETCH],
            read_entry,
        )
    }

    pub(crate) fn record_digest(
        &self,
        id: i64,
        document_id: &str,
        digest: &[u8; 32],
    ) -> Result<()> {
        ensure_sealed(&self.db, id)?;
        if self.db.execute(
            "UPDATE entries SET digest=?3 WHERE measure_id=?1 AND document_id=?2 AND directory=0 AND bytes IS NOT NULL
                 AND duplicate_reference IS NULL",
            params![id, document_id, digest],
        )? != 1 {
            return Err(InventoryError::Invalid("Document indisponible pour la vérification."));
        }
        Ok(())
    }

    pub(crate) fn verification_candidates(
        &self,
        id: i64,
        document_id: &str,
        page: usize,
    ) -> Result<Page<Entry>> {
        ensure_sealed(&self.db, id)?;
        let sql = format!("SELECT {ENTRY_COLUMNS} FROM entries e WHERE measure_id=?1 AND document_id!=?2
            AND duplicate_reference=document_id AND (bytes, digest)=(SELECT bytes, digest FROM entries
                 WHERE measure_id=?1 AND document_id=?2)
            ORDER BY document_id LIMIT ?3 OFFSET ?4");
        self.page(
            &sql,
            params![id, document_id, PAGE_FETCH, offset(page)?],
            read_entry,
        )
    }

    /// The caller records a reference only after freshly comparing the bytes.
    /// A self-reference starts a group; by itself it certifies no duplicate.
    pub(crate) fn record_verified_group(
        &self,
        id: i64,
        document_id: &str,
        reference_id: &str,
    ) -> Result<()> {
        ensure_sealed(&self.db, id)?;
        if self.db.execute(
            "UPDATE entries AS e SET duplicate_reference=?3 WHERE e.measure_id=?1 AND e.document_id=?2
                 AND e.digest IS NOT NULL AND e.duplicate_reference IS NULL
                 AND (?2=?3 OR EXISTS (SELECT 1 FROM entries ref WHERE ref.measure_id=e.measure_id
                     AND ref.document_id=?3 AND ref.duplicate_reference=ref.document_id
                     AND ref.digest=e.digest AND ref.bytes=e.bytes))",
            params![id, document_id, reference_id],
        )? != 1 {
            return Err(InventoryError::Invalid("La comparaison de contenu ne correspond pas à cet inventaire."));
        }
        Ok(())
    }

    pub(crate) fn duplicate_groups(&self, id: i64, page: usize) -> Result<Page<DuplicateGroup>> {
        ensure_sealed(&self.db, id)?;
        self.page(
            "SELECT duplicate_reference, bytes, COUNT(*) FROM entries WHERE measure_id=?1
                 AND duplicate_reference IS NOT NULL GROUP BY duplicate_reference HAVING COUNT(*)>1
                 ORDER BY bytes DESC, duplicate_reference LIMIT ?2 OFFSET ?3",
            params![id, PAGE_FETCH, offset(page)?],
            |r| {
                Ok(DuplicateGroup {
                    reference_id: r.get(0)?,
                    bytes: u64::from_be_bytes(r.get(1)?),
                    files: read_count(r, 2)?,
                })
            },
        )
    }

    pub(crate) fn duplicate_members(
        &self,
        id: i64,
        reference_id: &str,
        page: usize,
    ) -> Result<Page<Entry>> {
        ensure_sealed(&self.db, id)?;
        let sql = format!(
            "SELECT {ENTRY_COLUMNS} FROM entries WHERE measure_id=?1 AND duplicate_reference=?2
            ORDER BY name_fold, name, document_id LIMIT ?3 OFFSET ?4"
        );
        self.page(
            &sql,
            params![id, reference_id, PAGE_FETCH, offset(page)?],
            read_entry,
        )
    }

    fn page<T>(
        &self,
        statement: &str,
        params: impl rusqlite::Params,
        read: impl FnMut(&Row<'_>) -> rusqlite::Result<T>,
    ) -> Result<Page<T>> {
        let mut statement = self.db.prepare(statement)?;
        let mut rows = statement
            .query_map(params, read)?
            .collect::<rusqlite::Result<Vec<T>>>()?;
        let has_more = rows.len() > PAGE_SIZE;
        rows.truncate(PAGE_SIZE);
        Ok(Page { rows, has_more })
    }
}

fn has_schema(db: &Connection) -> Result<bool> {
    let identity: i64 = db.pragma_query_value(None, "application_id", |row| row.get(0))?;
    let version: i64 = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
    match (identity, version) {
        (0, 0) => Ok(false),
        (APPLICATION_ID, SCHEMA_VERSION) => Ok(true),
        _ => Err(InventoryError::Invalid(
            "Format d’inventaire Android incompatible.",
        )),
    }
}

fn ensure_writing(db: &Connection, id: i64) -> Result<()> {
    require_measure(
        db,
        "SELECT EXISTS(SELECT 1 FROM measures WHERE id=?1 AND sealed_at IS NULL)",
        id,
    )
}

fn ensure_sealed(db: &Connection, id: i64) -> Result<()> {
    require_measure(
        db,
        "SELECT EXISTS(SELECT 1 FROM measures WHERE id=?1 AND sealed_at IS NOT NULL)",
        id,
    )
}

fn require_measure(db: &Connection, sql: &str, id: i64) -> Result<()> {
    if db.query_row(sql, [id], |r| r.get::<_, bool>(0))? {
        Ok(())
    } else {
        Err(InventoryError::Missing(
            "Inventaire introuvable ou dans un état incompatible.",
        ))
    }
}

fn read_measure(r: &Row<'_>) -> rusqlite::Result<Measure> {
    Ok(Measure {
        id: r.get(0)?,
        source_key: r.get(1)?,
        root_id: r.get(2)?,
        label: r.get(3)?,
        saved_at_ms: r.get(4)?,
        totals: Totals {
            files: read_count(r, 5)?,
            directories: read_count(r, 6)?,
            known_bytes: u128::from_be_bytes(r.get(7)?),
            unknown_sizes: read_count(r, 8)?,
            unreadable_directories: read_count(r, 9)?,
            skipped_aliases: read_count(r, 10)?,
        },
        kept: r.get(11)?,
    })
}

fn read_entry(r: &Row<'_>) -> rusqlite::Result<Entry> {
    Ok(Entry {
        document_id: r.get(0)?,
        parent_id: r.get(1)?,
        name: r.get(2)?,
        directory: r.get(3)?,
        bytes: r.get::<_, Option<[u8; 8]>>(4)?.map(u64::from_be_bytes),
        modified_ms: r.get(5)?,
    })
}

fn read_count(row: &Row<'_>, index: usize) -> rusqlite::Result<u64> {
    let value = row.get(index)?;
    u64::try_from(value).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(index, value))
}

fn sql_count(value: u64) -> Result<i64> {
    i64::try_from(value).map_err(|_| InventoryError::Invalid("Compteur d’inventaire hors limites."))
}

fn offset(page: usize) -> Result<i64> {
    page.checked_mul(PAGE_SIZE)
        .and_then(|offset| i64::try_from(offset).ok())
        .ok_or(InventoryError::Invalid("Numéro de page hors limites."))
}

fn extension(name: &str) -> String {
    name.rsplit_once('.')
        .filter(|(stem, suffix)| !stem.is_empty() && !suffix.is_empty())
        .map_or_else(String::new, |(_, extension)| extension.to_lowercase())
}

fn write_jsonl(writer: &mut impl Write, record: Value) -> Result<()> {
    serde_json::to_writer(&mut *writer, &record)?;
    writer.write_all(b"\n")?;
    Ok(())
}

fn check_cancelled(mut cancelled: impl FnMut() -> bool) -> Result<()> {
    if cancelled() {
        Err(InventoryError::Invalid("Analyse annulée."))
    } else {
        Ok(())
    }
}

fn missing_files(db: &Connection, scanned: i64, opposite: i64) -> Result<u64> {
    Ok(db.query_row(
        "SELECT COUNT(*) FROM entries a WHERE a.measure_id=?1 AND a.directory=0
         AND NOT EXISTS (SELECT 1 FROM entries b WHERE b.measure_id=?2 AND b.document_id=a.document_id AND b.directory=0)",
        params![scanned, opposite], |r| read_count(r, 0),
    )?)
}

fn project_categories(db: &Connection, id: i64, cancelled: &impl Fn() -> bool) -> Result<Totals> {
    let mut files = db.prepare(
        "SELECT extension, bytes FROM entries WHERE measure_id=?1 AND directory=0 ORDER BY extension",
    )?;
    let mut files = files.query([id])?;
    let mut add = db.prepare(
        "INSERT INTO categories(measure_id, extension, files, known_bytes, unknown_sizes) VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;
    let mut group = Category {
        extension: String::new(),
        files: 0,
        known_bytes: 0,
        unknown_sizes: 0,
    };
    let mut totals = Totals::default();
    while let Some(file) = files.next()? {
        check_cancelled(cancelled)?;
        let extension = file.get_ref(0)?.as_str().map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(
                0,
                rusqlite::types::Type::Text,
                Box::new(error),
            )
        })?;
        if group.extension != extension {
            if group.files > 0 {
                add.execute(params![
                    id,
                    group.extension,
                    sql_count(group.files)?,
                    group.known_bytes.to_be_bytes(),
                    sql_count(group.unknown_sizes)?
                ])?;
            }
            group = Category {
                extension: extension.to_owned(),
                files: 0,
                known_bytes: 0,
                unknown_sizes: 0,
            };
        }
        group.files += 1;
        totals.files += 1;
        match file.get::<_, Option<[u8; 8]>>(1)? {
            Some(bytes) => {
                let bytes = u128::from(u64::from_be_bytes(bytes));
                group.known_bytes += bytes;
                totals.known_bytes += bytes;
            }
            None => {
                group.unknown_sizes += 1;
                totals.unknown_sizes += 1;
            }
        }
    }
    if group.files > 0 {
        add.execute(params![
            id,
            group.extension,
            sql_count(group.files)?,
            group.known_bytes.to_be_bytes(),
            sql_count(group.unknown_sizes)?
        ])?;
    }
    Ok(totals)
}

fn project_directories(db: &Connection, id: i64, cancelled: &impl Fn() -> bool) -> Result<()> {
    let mut scan = db.prepare(
        "SELECT sequence, document_id FROM entries WHERE measure_id=?1 AND directory=1 AND sequence<?2
         ORDER BY sequence DESC LIMIT 100",
    )?;
    let mut child_sizes = db.prepare(
        "SELECT directory, bytes, subtree_bytes FROM entries WHERE measure_id=?1 AND parent_id=?2",
    )?;
    let mut update = db.prepare("UPDATE entries SET subtree_bytes=?2 WHERE sequence=?1")?;
    let mut before = i64::MAX;
    loop {
        // Parent records precede children. The reverse sequence projects each
        // directory's descendants without retaining the tree in memory.
        let page = scan
            .query_map(params![id, before], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if page.is_empty() {
            break;
        }
        for (sequence, document_id) in page {
            check_cancelled(cancelled)?;
            let mut children = child_sizes.query(params![id, document_id])?;
            let mut bytes = 0u128;
            while let Some(child) = children.next()? {
                check_cancelled(cancelled)?;
                if child.get::<_, bool>(0)? {
                    bytes += u128::from_be_bytes(child.get(2)?);
                } else if let Some(size) = child.get::<_, Option<[u8; 8]>>(1)? {
                    bytes += u128::from(u64::from_be_bytes(size));
                }
            }
            update.execute(params![sequence, bytes.to_be_bytes()])?;
            before = sequence;
        }
    }
    Ok(())
}

// Big-endian blobs keep the full unsigned sizes sortable in SQLite, where
// native INTEGER would lose values above i64::MAX and sums could overflow.
const SCHEMA: &str = "
CREATE TABLE measures (
  id INTEGER PRIMARY KEY AUTOINCREMENT, source_key TEXT NOT NULL, root_id TEXT NOT NULL, label TEXT NOT NULL,
  sealed_at INTEGER, kept INTEGER NOT NULL DEFAULT 0 CHECK(kept IN (0,1)),
  files INTEGER, directories INTEGER, known_bytes BLOB, unknown_sizes INTEGER,
  unreadable_directories INTEGER, skipped_aliases INTEGER
) STRICT;
CREATE INDEX kept_measures ON measures(sealed_at DESC, id DESC) WHERE kept=1;
CREATE TABLE entries (
  sequence INTEGER PRIMARY KEY, measure_id INTEGER NOT NULL REFERENCES measures(id) ON DELETE CASCADE,
  document_id TEXT NOT NULL, parent_id TEXT, name TEXT NOT NULL, name_fold TEXT NOT NULL,
  directory INTEGER NOT NULL CHECK(directory IN (0,1)), listing INTEGER NOT NULL CHECK(listing IN (0,1,2)),
  bytes BLOB CHECK(bytes IS NULL OR length(bytes)=8), modified_ms INTEGER, extension TEXT NOT NULL DEFAULT '',
  aliases INTEGER NOT NULL DEFAULT 0, subtree_bytes BLOB CHECK(subtree_bytes IS NULL OR length(subtree_bytes)=16),
  digest BLOB CHECK(digest IS NULL OR length(digest)=32), duplicate_reference TEXT,
  UNIQUE(measure_id, document_id)
) STRICT;
CREATE INDEX entries_pending ON entries(measure_id, sequence) WHERE listing=0;
CREATE INDEX entries_child ON entries(measure_id, parent_id, directory DESC, name_fold, name, document_id);
CREATE INDEX entries_folder ON entries(measure_id, sequence) WHERE directory=1;
CREATE INDEX entries_sizes ON entries(measure_id, bytes, document_id) WHERE directory=0;
CREATE INDEX entries_category ON entries(measure_id, extension) WHERE directory=0;
CREATE INDEX verified_digest ON entries(measure_id, bytes, digest, document_id) WHERE duplicate_reference IS NOT NULL;
CREATE INDEX verified_group ON entries(measure_id, duplicate_reference) WHERE duplicate_reference IS NOT NULL;
CREATE TABLE categories (
  measure_id INTEGER NOT NULL REFERENCES measures(id) ON DELETE CASCADE,
  extension TEXT NOT NULL, files INTEGER NOT NULL, known_bytes BLOB NOT NULL CHECK(length(known_bytes)=16),
  unknown_sizes INTEGER NOT NULL, PRIMARY KEY(measure_id, extension)
) STRICT, WITHOUT ROWID;";

#[cfg(test)]
mod tests {
    use super::*;

    fn document(id: &str, parent: &str, name: &str, bytes: Option<u64>) -> Entry {
        Entry {
            document_id: id.into(),
            parent_id: Some(parent.into()),
            name: name.into(),
            directory: false,
            bytes,
            modified_ms: Some(12),
        }
    }

    fn directory(id: &str, parent: &str, name: &str) -> Entry {
        Entry {
            directory: true,
            ..document(id, parent, name, None)
        }
    }

    #[test]
    fn keeps_only_explicitly_saved_inventories_across_reopen() {
        let temporary = tempfile::tempdir().unwrap();
        let database = temporary.path().join("inventories.sqlite");
        let saved;
        let omitted;
        {
            let store = Inventory::open(&database).unwrap();
            saved = store.begin("content://tree/a", "a", "A").unwrap();
            assert!(store.measure(saved).is_err());
            assert!(store.finish(saved).is_err());
            store.complete_directory(saved, "a", true).unwrap();
            assert!(!store.finish(saved).unwrap().kept);
            assert!(store.history(0).unwrap().rows.is_empty());
            store.save(saved).unwrap();
            store.discard_unkept(saved).unwrap();
            omitted = store.begin("content://tree/b", "b", "B").unwrap();
            store.complete_directory(omitted, "b", true).unwrap();
            store.finish(omitted).unwrap();
            assert_eq!(store.history(0).unwrap().rows.len(), 1);
        }
        let store = Inventory::open(&database).unwrap();
        store.cleanup_unkept().unwrap();
        assert!(store.measure(saved).unwrap().kept);
        assert!(store.measure(omitted).is_err());
        assert_eq!(store.entry(saved, "a").unwrap().parent_id, None);
    }

    #[test]
    fn can_open_a_reader_while_another_connection_writes() {
        let temporary = tempfile::tempdir().unwrap();
        let path = temporary.path().join("inventories.sqlite");
        let mut writer = Inventory::open(&path).unwrap();
        let id = writer.begin("content://tree/a", "a", "A").unwrap();
        writer.complete_directory(id, "a", true).unwrap();
        writer.finish(id).unwrap();
        writer.save(id).unwrap();
        let transaction = writer
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        let reader = Inventory::open(&path).unwrap();
        assert_eq!(reader.history(0).unwrap().rows[0].id, id);
        transaction.rollback().unwrap();
    }

    #[test]
    fn groups_subtrees_and_sizes_without_inventing_unknown_metadata() {
        let store = Inventory::open(Path::new(":memory:")).unwrap();
        let id = store.begin("content://tree/a", "root", "Dossier").unwrap();
        let (first, folder) = store.next_directory(id, 0).unwrap().unwrap();
        assert_eq!(folder, "root");
        assert!(store.next_directory(id, first).unwrap().is_none());
        store
            .add_entries(
                id,
                &[
                    directory("opaque-a", "root", "École"),
                    document("opaque-b", "root", "Photo.PNG", Some(u64::MAX)),
                ],
            )
            .unwrap();
        // Found while the first folder is still being read.
        let (second, folder) = store.next_directory(id, first).unwrap().unwrap();
        assert_eq!(folder, "opaque-a");
        assert!(store.next_directory(id, second).unwrap().is_none());
        store.complete_directory(id, "root", true).unwrap();
        store
            .add_entries(
                id,
                &[
                    document("opaque-c", "opaque-a", "Deuxième.png", Some(10)),
                    document("opaque-d", "opaque-a", "École.txt", None),
                    directory("root", "opaque-a", "alias"),
                ],
            )
            .unwrap();
        store.complete_directory(id, "opaque-a", true).unwrap();
        assert!(store.next_directory(id, 0).unwrap().is_none());
        let finished = store.finish(id).unwrap();
        assert_eq!(finished.totals.directories, 2);
        assert_eq!(finished.totals.files, 3);
        assert_eq!(finished.totals.known_bytes, u128::from(u64::MAX) + 10);
        assert_eq!(finished.totals.unknown_sizes, 1);
        assert_eq!(finished.totals.skipped_aliases, 1);
        assert_eq!(finished.totals.coverage(), ScopeCoverage::Partial);
        assert_eq!(store.directory_bytes(id, "opaque-a").unwrap(), 10);
        assert_eq!(
            store.directory_bytes(id, "root").unwrap(),
            u128::from(u64::MAX) + 10
        );
        assert_eq!(
            store
                .query(id, Query::Search("éCOLE"), 0)
                .unwrap()
                .rows
                .len(),
            2
        );
        assert_eq!(
            store.query(id, Query::Children("root"), 0).unwrap().rows[0].document_id,
            "opaque-a"
        );
        assert_eq!(
            store.query(id, Query::Largest, 0).unwrap().rows[0].bytes,
            Some(u64::MAX)
        );
        let categories = store.statistics(id, 0).unwrap().rows;
        assert_eq!(categories[0].extension, "png");
        assert_eq!(categories[0].known_bytes, u128::from(u64::MAX) + 10);
        assert_eq!(categories[1].unknown_sizes, 1);
    }

    /// ADR 0096, tranche 4b: the tablet search on the common model keeps
    /// unknown sizes apart and treats folder totals as lower bounds.
    #[test]
    fn criteria_search_judges_documents_in_three_values() {
        use crate::tablet_criteria::{Condition, expression, prepare};
        let store = Inventory::open(Path::new(":memory:")).unwrap();
        let id = store.begin("content://tree/a", "root", "Dossier").unwrap();
        store.next_directory(id, 0).unwrap();
        store
            .add_entries(
                id,
                &[
                    directory("opaque-a", "root", "École"),
                    document("opaque-b", "root", "Photo.PNG", Some(u64::MAX)),
                ],
            )
            .unwrap();
        store.complete_directory(id, "root", true).unwrap();
        store.next_directory(id, 0).unwrap();
        store
            .add_entries(
                id,
                &[
                    document("opaque-c", "opaque-a", "Deuxième.png", Some(10)),
                    document("opaque-d", "opaque-a", "École.txt", None),
                ],
            )
            .unwrap();
        store.complete_directory(id, "opaque-a", true).unwrap();
        let measure = store.finish(id).unwrap();
        let search = |name: &str, combine, conditions: &[Condition]| {
            let expr = expression(name, combine, conditions).unwrap().unwrap();
            let prepared = prepare(&expr, measure.saved_at_ms).unwrap();
            store.search_criteria(id, &prepared, 0).unwrap()
        };
        let condition = |field, value: &str, except| Condition {
            field,
            value: value.into(),
            except,
        };
        let either = search(
            "",
            1,
            &[condition(0, "éCOLE", false), condition(1, "png", false)],
        );
        assert_eq!((either.matches, either.unknown), (4, 0));
        let mut names: Vec<_> = either.rows.iter().map(|e| e.name.as_str()).collect();
        names.sort_unstable();
        assert_eq!(names, ["Deuxième.png", "Photo.PNG", "École", "École.txt"]);
        // At most 5 bytes: the unknown size is counted, the folder holding
        // 10 known bytes is proven larger.
        let small = search("", 0, &[condition(3, "5", false)]);
        assert_eq!((small.matches, small.unknown), (0, 1));
        // The name field joins by AND; Except removes the PNG files.
        let except = search("e", 0, &[condition(1, "png", true)]);
        let mut names: Vec<_> = except.rows.iter().map(|e| e.name.as_str()).collect();
        names.sort_unstable();
        assert_eq!(names, ["École", "École.txt"]);
        // Modified long before the measurement.
        let old = search("", 0, &[condition(4, "1", false)]);
        assert_eq!((old.matches, old.unknown), (4, 0));
        // A complete measure makes the folder totals exact: a folder of
        // 10 bytes is proven within a maximum of 50.
        let full = store.begin("content://tree/b", "root", "Complet").unwrap();
        store.next_directory(full, 0).unwrap();
        store
            .add_entries(full, &[directory("dir-b", "root", "Dossier")])
            .unwrap();
        store.complete_directory(full, "root", true).unwrap();
        store.next_directory(full, 0).unwrap();
        store
            .add_entries(full, &[document("file-b", "dir-b", "a.bin", Some(10))])
            .unwrap();
        store.complete_directory(full, "dir-b", true).unwrap();
        let complete = store.finish(full).unwrap();
        let expr = expression("", 0, &[condition(3, "50", false)])
            .unwrap()
            .unwrap();
        let prepared = prepare(&expr, complete.saved_at_ms).unwrap();
        let bounded = store.search_criteria(full, &prepared, 0).unwrap();
        assert_eq!((bounded.matches, bounded.unknown), (2, 0));
    }

    #[test]
    fn cancellation_keeps_unfinished_projection_private_and_retriable() {
        let store = Inventory::open(Path::new(":memory:")).unwrap();
        let id = store.begin("content://tree/a", "root", "A").unwrap();
        store
            .add_entries(id, &[document("one", "root", "a.bin", Some(3))])
            .unwrap();
        store.complete_directory(id, "root", true).unwrap();
        let calls = std::cell::Cell::new(0);
        assert!(
            store
                .finish_cancellable(id, || {
                    calls.set(calls.get() + 1);
                    calls.get() > 2
                })
                .is_err()
        );
        assert!(store.measure(id).is_err());
        assert_eq!(store.finish(id).unwrap().totals.known_bytes, 3);
    }

    #[test]
    fn a_resumed_measure_matches_an_uninterrupted_one() {
        type Folder = (&'static str, Vec<Entry>);
        let folders: [Folder; 4] = [
            (
                "root",
                vec![
                    directory("a", "root", "a"),
                    directory("b", "root", "b"),
                    document("top", "root", "top.txt", Some(1)),
                ],
            ),
            (
                "a",
                vec![
                    directory("c", "a", "c"),
                    document("a1", "a", "a1.txt", Some(10)),
                    directory("root", "a", "alias"),
                    document("a2", "a", "a2.txt", None),
                ],
            ),
            ("b", vec![document("b1", "b", "b1.txt", Some(100))]),
            ("c", vec![document("c1", "c", "c1.txt", Some(1000))]),
        ];
        let read = |store: &Inventory, id, folder: &str| {
            let (_, entries) = folders.iter().find(|(name, _)| *name == folder).unwrap();
            store.add_entries(id, entries).unwrap();
            store.complete_directory(id, folder, true).unwrap();
        };
        let finish = |store: &Inventory, id| {
            let mut last = 0;
            while let Some((sequence, folder)) = store.next_directory(id, last).unwrap() {
                last = sequence;
                read(store, id, &folder);
            }
            let measure = store.finish(id).unwrap();
            let sizes = ["root", "a", "b", "c"].map(|f| store.directory_bytes(id, f).unwrap());
            (measure.totals, sizes)
        };
        let whole = Inventory::open(Path::new(":memory:")).unwrap();
        let expected = finish(&whole, whole.begin("content://t", "root", "A").unwrap());
        assert_eq!(expected.1, [1111, 1010, 100, 1000]);
        assert_eq!(expected.0.skipped_aliases, 1);

        // Cut while `a` is half read, although its subfolder is already read.
        let store = Inventory::open(Path::new(":memory:")).unwrap();
        let other = store.begin("content://other", "a", "Autre").unwrap();
        store
            .add_entries(other, &[document("a1", "a", "a1.txt", Some(5))])
            .unwrap();
        let id = store.begin("content://t", "root", "A").unwrap();
        read(&store, id, "root");
        store.add_entries(id, &folders[1].1[..3]).unwrap();
        read(&store, id, "c");
        assert_eq!(store.found(id).unwrap(), 6);
        store.resume(id).unwrap();
        // Only the three children of the root remain, `a` and `b` to be read.
        assert_eq!(store.found(id).unwrap(), 3);
        assert!(store.is_unfinished(id).unwrap());
        // Another unfinished measure with the same identifiers is left alone.
        assert_eq!(store.found(other).unwrap(), 1);
        assert_eq!(finish(&store, id), expected);
        assert!(!store.is_unfinished(id).unwrap());
        assert!(store.resume(id).is_err());

        // Cut before the root has answered.
        let id = store.begin("content://t", "root", "A").unwrap();
        store.resume(id).unwrap();
        assert_eq!(finish(&store, id), expected);
    }

    #[test]
    fn exports_a_sealed_scope_with_exact_numbers_and_an_unambiguous_footer() {
        let store = Inventory::open(Path::new(":memory:")).unwrap();
        let id = store.begin("content://tree/a", "root", "A").unwrap();
        let amount = u64::MAX;
        store
            .add_entries(
                id,
                &[
                    document("one", "root", "École\nphoto", Some(amount)),
                    document("two", "root", "Image", None),
                ],
            )
            .unwrap();
        store.complete_directory(id, "root", true).unwrap();
        store.finish(id).unwrap();
        let mut bytes = Vec::new();
        store.export_jsonl(id, &mut bytes, || false).unwrap();
        let rows: Vec<Value> = String::from_utf8(bytes)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(rows.len(), 5);
        assert_eq!(rows[0]["coverage"], "partial");
        assert_eq!(rows[1]["kind"], "directory");
        assert_eq!(rows[2]["logical_bytes"], amount.to_string());
        assert_eq!(rows[2]["name"], "École\nphoto");
        assert!(rows[3]["logical_bytes"].is_null());
        assert_eq!(rows[4]["record"], "footer");
        assert_eq!(rows[4]["entries"], "3");
        assert_eq!(rows[4]["totals"], rows[0]["totals"]);
        assert_eq!(rows[4]["scope"], rows[0]["scope"]);

        let mut cancelled_output = Vec::new();
        let mut calls = 0;
        assert!(
            store
                .export_jsonl(id, &mut cancelled_output, || {
                    calls += 1;
                    calls == 3
                })
                .is_err()
        );
        assert!(
            !String::from_utf8(cancelled_output)
                .unwrap()
                .contains("footer")
        );
    }

    #[test]
    fn partial_listing_does_not_turn_missing_files_into_removals() {
        let store = Inventory::open(Path::new(":memory:")).unwrap();
        let before = store.begin("content://tree/a", "root", "Avant").unwrap();
        store
            .add_entries(
                before,
                &[
                    document("changed", "root", "f", Some(2)),
                    document("unseen", "root", "g", Some(3)),
                ],
            )
            .unwrap();
        store.complete_directory(before, "root", true).unwrap();
        store.finish(before).unwrap();
        let after = store.begin("content://tree/a", "root", "Après").unwrap();
        store
            .add_entries(
                after,
                &[
                    document("changed", "root", "f", Some(4)),
                    document("new", "root", "h", Some(2)),
                ],
            )
            .unwrap();
        store.complete_directory(after, "root", false).unwrap();
        store.finish(after).unwrap();
        let diff = store.compare(before, after).unwrap();
        assert_eq!(diff.added_files, 1);
        assert_eq!(diff.changed_files, 1);
        assert_eq!(diff.removed_files, 0);
        assert_eq!(diff.uncertain_files, 1);
        let remote = store.begin("content://other/b", "root", "Autre").unwrap();
        store.complete_directory(remote, "root", true).unwrap();
        store.finish(remote).unwrap();
        assert!(matches!(
            store.compare(before, remote),
            Err(InventoryError::IncompatibleSources)
        ));
    }

    #[test]
    fn groups_require_explicit_verification_after_size_and_digest_reduction() {
        let store = Inventory::open(Path::new(":memory:")).unwrap();
        let id = store.begin("content://tree/a", "root", "A").unwrap();
        store
            .add_entries(
                id,
                &[
                    document("a", "root", "A.bin", Some(10)),
                    document("b", "root", "B.bin", Some(10)),
                    document("c", "root", "C.bin", Some(10)),
                    document("d", "root", "D.bin", None),
                ],
            )
            .unwrap();
        store.complete_directory(id, "root", true).unwrap();
        store.finish(id).unwrap();
        assert_eq!(store.duplicate_candidates(id, 0).unwrap().rows.len(), 3);
        store.record_digest(id, "a", &[1; 32]).unwrap();
        store.record_digest(id, "b", &[1; 32]).unwrap();
        store.record_digest(id, "c", &[2; 32]).unwrap();
        assert!(store.duplicate_groups(id, 0).unwrap().rows.is_empty());
        store.record_verified_group(id, "a", "a").unwrap();
        assert_eq!(
            store.verification_candidates(id, "b", 0).unwrap().rows[0].document_id,
            "a"
        );
        assert!(store.record_verified_group(id, "c", "a").is_err());
        store.record_verified_group(id, "b", "a").unwrap();
        assert_eq!(store.duplicate_groups(id, 0).unwrap().rows[0].files, 2);
        assert_eq!(store.duplicate_members(id, "a", 0).unwrap().rows.len(), 2);
        store.reset_verification(id).unwrap();
        assert!(store.duplicate_groups(id, 0).unwrap().rows.is_empty());
    }

    #[test]
    fn child_pages_stay_bounded_and_stable_across_equal_names() {
        let store = Inventory::open(Path::new(":memory:")).unwrap();
        let id = store.begin("content://tree/a", "root", "A").unwrap();
        let children: Vec<_> = (0..=PAGE_SIZE)
            .rev()
            .map(|index| document(&format!("key-{index:03}"), "root", "Même nom", Some(1)))
            .collect();
        store.add_entries(id, &children).unwrap();
        store.complete_directory(id, "root", true).unwrap();
        store.finish(id).unwrap();
        let first = store.query(id, Query::Children("root"), 0).unwrap();
        let second = store.query(id, Query::Children("root"), 1).unwrap();
        assert_eq!(first.rows.len(), PAGE_SIZE);
        assert_eq!(first.rows[0].document_id, "key-000");
        assert!(first.has_more);
        assert_eq!(second.rows.len(), 1);
        assert!(!second.has_more);
        assert_eq!(second.rows[0].document_id, format!("key-{PAGE_SIZE:03}"));

        let first = store.duplicate_candidates_after(id, None).unwrap();
        let cursor = first.rows.last().unwrap();
        let second = store.duplicate_candidates_after(id, Some(cursor)).unwrap();
        assert_eq!(first.rows.len(), PAGE_SIZE);
        assert_eq!(second.rows.len(), 1);
        assert_eq!(second.rows[0].document_id, format!("key-{PAGE_SIZE:03}"));
    }
}
