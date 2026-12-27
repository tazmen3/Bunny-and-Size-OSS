//! SQLite inventories of remote listings, keyed by opaque provider IDs.
use crate::{Durability, inventory::Error};
use rusqlite::{Connection, OptionalExtension, params};
use sortsize_core::{
    CancellationToken,
    storage_connectors::{RemoteEntry, RemoteError, RemoteKind, RemoteSource},
};
use std::path::Path;

const FOLDER: i64 = 1;
const FILE: i64 = 2;
const UNKNOWN: i64 = 3;
const KEY_LIMIT: usize = 32768;
const ENTRIES_PER_PAGE: usize = 4096;
/// Pages in a row that bring nothing new before a listing counts as endless.
const EMPTY_PAGES: u32 = 32;
/// A cursor over a whole tree grows with the number of folders.
const TREE_CURSOR_LIMIT: usize = 1 << 20;
pub const BROWSE_PAGE: u32 = 200;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    pub known_bytes: u128,
    pub files: i64,
    pub directories: i64,
    pub unknown: i64,
    pub incomplete: i64,
}

impl Summary {
    pub fn complete(&self) -> bool {
        self.incomplete == 0 && self.unknown == 0
    }

    fn add(&mut self, kind: i64, bytes: Option<u64>) {
        match (kind, bytes) {
            (FOLDER, _) => self.directories += 1,
            (FILE, Some(bytes)) => {
                self.files += 1;
                self.known_bytes += u128::from(bytes);
            }
            (FILE, None) => {
                self.files += 1;
                self.unknown += 1;
            }
            _ => self.unknown += 1,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Entry {
    pub id: String,
    pub name: String,
    pub kind: RemoteKind,
}

pub struct FolderPage {
    pub folder: String,
    pub parent: Option<String>,
    pub entries: Vec<Entry>,
    pub next: bool,
}

#[derive(Debug)]
pub enum ScanError {
    Store(Error),
    Source(RemoteError),
}

impl From<Error> for ScanError {
    fn from(error: Error) -> Self {
        Self::Store(error)
    }
}

impl From<rusqlite::Error> for ScanError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Store(error.into())
    }
}

/// Stable local namespace for one account. The provider account identifier is
/// never used as a path or exposed to the offline browser.
pub fn account_key(provider: &str, account: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut digest = Sha256::new();
    digest.update(provider.as_bytes());
    digest.update([0]);
    digest.update(account.as_bytes());
    format!("{:x}", digest.finalize())
}

pub struct Inventory(Connection);

impl Inventory {
    pub fn open(path: &Path) -> Result<Self, Error> {
        let db = crate::open(path, Durability::Retained)?;
        let version = db.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))?;
        let application =
            db.pragma_query_value(None, "application_id", |row| row.get::<_, i64>(0))?;
        match (application, version) {
            (0x42524d54, 1) => {}
            (0, 0) => {
                db.execute_batch(
                    "BEGIN IMMEDIATE;
                     CREATE TABLE IF NOT EXISTS measurement(
                         singleton INTEGER PRIMARY KEY CHECK(singleton=0), root TEXT NOT NULL,
                         bytes TEXT NOT NULL, files INTEGER NOT NULL, directories INTEGER NOT NULL,
                         unknown INTEGER NOT NULL, incomplete INTEGER NOT NULL
                     );
                     CREATE TABLE IF NOT EXISTS entries(
                         id INTEGER PRIMARY KEY, remote TEXT NOT NULL UNIQUE,
                         parent INTEGER REFERENCES entries(id), name TEXT NOT NULL,
                         kind INTEGER NOT NULL, bytes BLOB, pending INTEGER NOT NULL DEFAULT 0
                     );
                     CREATE INDEX IF NOT EXISTS by_parent ON entries(parent, kind, name, id);
                     CREATE INDEX IF NOT EXISTS pending_folder ON entries(id) WHERE pending=1;
                     PRAGMA application_id=0x42524d54;
                     PRAGMA user_version=1;
                     COMMIT;",
                )?;
            }
            _ => return Err(Error::Contract("unsupported remote inventory version")),
        }
        Ok(Self(db))
    }

    pub fn summary(&self) -> Result<Option<(String, Summary)>, Error> {
        self.0
            .query_row(
                "SELECT root, bytes, files, directories, unknown, incomplete FROM measurement",
                [],
                |row| {
                    let known_bytes = row.get::<_, String>(1)?.parse().map_err(|_| {
                        rusqlite::Error::InvalidColumnType(
                            1,
                            "bytes".into(),
                            rusqlite::types::Type::Text,
                        )
                    })?;
                    Ok((
                        row.get(0)?,
                        Summary {
                            known_bytes,
                            files: row.get(2)?,
                            directories: row.get(3)?,
                            unknown: row.get(4)?,
                            incomplete: row.get(5)?,
                        },
                    ))
                },
            )
            .optional()
            .map_err(Into::into)
    }

    /// Names of the folders that could not be read completely, from the root,
    /// at most `limit`. Inventories saved before 0.7 only keep their count.
    pub fn unread(&self, limit: u32) -> Result<Vec<String>, Error> {
        let mut query = self.0.prepare(
            "WITH RECURSIVE path(start, parent, name) AS (
                 SELECT * FROM (SELECT id, parent, name FROM entries
                                WHERE kind=1 AND pending=2 ORDER BY id LIMIT ?1)
                 UNION ALL
                 SELECT path.start, up.parent, up.name || '/' || path.name
                 FROM path JOIN entries up ON up.id=path.parent WHERE up.parent IS NOT NULL
             )
             SELECT path.name FROM path LEFT JOIN entries up ON up.id=path.parent
             WHERE up.parent IS NULL ORDER BY path.start",
        )?;
        let names = query
            .query_map([limit], |row| row.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(names)
    }

    pub fn browse(&self, folder: Option<&str>, offset: u32) -> Result<Option<FolderPage>, Error> {
        let locator = match folder {
            Some(id) => id.to_owned(),
            None => match self.summary()? {
                Some((root, _)) => root,
                None => return Ok(None),
            },
        };
        let row: Option<(i64, String, Option<String>)> = self
            .0
            .query_row(
                "SELECT folder.id, folder.name, parent.remote FROM entries folder
             LEFT JOIN entries parent ON parent.id=folder.parent
             WHERE folder.remote=?1 AND folder.kind=1",
                [&locator],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let Some((id, folder, parent)) = row else {
            return Ok(None);
        };
        let mut query = self.0.prepare(
            "SELECT remote, name, kind, bytes FROM entries WHERE parent=?1
             ORDER BY kind, name, id LIMIT ?2 OFFSET ?3",
        )?;
        let mut entries = query
            .query_map(params![id, BROWSE_PAGE + 1, offset], |row| {
                let kind = match row.get(2)? {
                    FOLDER => RemoteKind::Directory,
                    FILE => RemoteKind::File {
                        logical_bytes: row.get::<_, Option<[u8; 8]>>(3)?.map(u64::from_be_bytes),
                    },
                    _ => RemoteKind::Unavailable,
                };
                Ok(Entry {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    kind,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let next = entries.len() > BROWSE_PAGE as usize;
        entries.truncate(BROWSE_PAGE as usize);
        Ok(Some(FolderPage {
            folder,
            parent,
            entries,
            next,
        }))
    }

    /// Reads the whole tree when the provider can, or else lists folders
    /// incrementally. The pending queue lives on disk. Cancellation,
    /// authentication failure and root-list failure roll the new measure back.
    pub fn scan(
        &mut self,
        provider: &mut impl RemoteSource,
        root: &str,
        label: &str,
        cancel: &CancellationToken,
    ) -> Result<Summary, ScanError> {
        if root.len() > KEY_LIMIT || label.is_empty() || label.len() > KEY_LIMIT {
            return Err(ScanError::Source(RemoteError::InvalidResponse));
        }
        let sizes = provider.capabilities().logical_sizes;
        let tx = self.0.transaction()?;
        let mut interrupted = false;
        tx.execute_batch("DELETE FROM entries; DELETE FROM measurement;")?;
        tx.execute(
            "INSERT INTO entries VALUES (1,?1,NULL,?2,1,NULL,1)",
            params![root, label],
        )?;
        let whole = read_tree(&tx, provider, root, sizes, cancel)?;
        let mut summary = whole.unwrap_or_default();
        loop {
            check_cancelled(cancel)?;
            let pending = tx
                .query_row(
                    "SELECT id, remote FROM entries WHERE pending=1 ORDER BY id LIMIT 1",
                    [],
                    |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
                )
                .optional()?;
            let Some((parent, folder)) = pending else {
                break;
            };
            let mut cursor: Option<String> = None;
            let mut stalled = 0;
            let before = summary.incomplete;
            loop {
                check_cancelled(cancel)?;
                let page = match provider.list(&folder, cursor.as_deref()) {
                    Ok(page) => page,
                    Err(error)
                        if matches!(
                            error,
                            RemoteError::Cancelled | RemoteError::Authentication
                        ) || (parent == 1 && cursor.is_none()) =>
                    {
                        return Err(ScanError::Source(error));
                    }
                    Err(error) => {
                        summary.incomplete += 1;
                        interrupted = matches!(
                            error,
                            RemoteError::Unavailable | RemoteError::RateLimited { .. }
                        );
                        break;
                    }
                };
                if page.entries.len() > ENTRIES_PER_PAGE {
                    return Err(ScanError::Source(RemoteError::InvalidResponse));
                }
                let mut insert = tx.prepare(
                    "INSERT INTO entries(remote,parent,name,kind,bytes,pending)
                     VALUES (?1,?2,?3,?4,?5,?6) ON CONFLICT(remote) DO NOTHING",
                )?;
                let mut added = false;
                for child in page.entries {
                    if child.id.is_empty()
                        || child.id.len() > KEY_LIMIT
                        || child.name.is_empty()
                        || child.name.len() > KEY_LIMIT
                    {
                        summary.incomplete += 1;
                        continue;
                    }
                    let (kind, bytes) = stored(child.kind, sizes);
                    let encoded = bytes.map(u64::to_be_bytes);
                    if insert.execute(params![
                        child.id,
                        parent,
                        child.name,
                        kind,
                        encoded,
                        kind == FOLDER,
                    ])? == 0
                    {
                        summary.incomplete += 1;
                        continue;
                    }
                    added = true;
                    summary.add(kind, bytes);
                }
                let Some(next) = page.next else { break };
                stalled = if added { 0 } else { stalled + 1 };
                if next.is_empty()
                    || next.len() > KEY_LIMIT
                    || cursor.as_ref() == Some(&next)
                    || stalled > EMPTY_PAGES
                {
                    summary.incomplete += 1;
                    break;
                }
                cursor = Some(next);
            }
            // 0: read, 1: waiting, 2: not read completely.
            let state = if summary.incomplete > before { 2 } else { 0 };
            tx.execute(
                "UPDATE entries SET pending=?2 WHERE id=?1",
                params![parent, state],
            )?;
            if interrupted {
                summary.incomplete +=
                    tx.execute("UPDATE entries SET pending=2 WHERE pending=1", [])? as i64;
                break;
            }
        }
        check_cancelled(cancel)?;
        tx.execute(
            "INSERT INTO measurement VALUES(0,?1,?2,?3,?4,?5,?6)",
            params![
                root,
                summary.known_bytes.to_string(),
                summary.files,
                summary.directories,
                summary.unknown,
                summary.incomplete
            ],
        )?;
        tx.commit()?;
        Ok(summary)
    }
}

fn stored(kind: RemoteKind, sizes: bool) -> (i64, Option<u64>) {
    match kind {
        RemoteKind::Directory => (FOLDER, None),
        RemoteKind::File { logical_bytes } => (FILE, logical_bytes.filter(|_| sizes)),
        RemoteKind::Unavailable => (UNKNOWN, None),
    }
}

/// Fills the entries from a listing of the whole tree. Entries come in any
/// order and may change on the way, so they are placed once all are known.
/// Returns nothing, and leaves the root waiting, when folders must be listed
/// one by one: the provider cannot do better, or its answer does not hold.
fn read_tree(
    tx: &Connection,
    provider: &mut impl RemoteSource,
    root: &str,
    sizes: bool,
    cancel: &CancellationToken,
) -> Result<Option<Summary>, ScanError> {
    tx.execute_batch(
        "DROP TABLE IF EXISTS temp.tree;
         CREATE TEMP TABLE tree(
             id INTEGER PRIMARY KEY, path TEXT NOT NULL UNIQUE, parent TEXT NOT NULL,
             remote TEXT NOT NULL UNIQUE, name TEXT NOT NULL, kind INTEGER NOT NULL,
             bytes BLOB, unread INTEGER NOT NULL
         );",
    )?;
    let summary = if gather_tree(tx, provider, root, sizes, cancel)? {
        place_tree(tx)?
    } else {
        None
    };
    tx.execute_batch("DROP TABLE temp.tree;")?;
    Ok(summary)
}

fn gather_tree(
    tx: &Connection,
    provider: &mut impl RemoteSource,
    root: &str,
    sizes: bool,
    cancel: &CancellationToken,
) -> Result<bool, ScanError> {
    let mut insert = tx.prepare(
        "INSERT OR REPLACE INTO temp.tree(path,parent,remote,name,kind,bytes,unread)
         VALUES (?1,?2,?3,?4,?5,?6,?7)",
    )?;
    // '0' follows '/', so the range holds everything below the folder.
    let mut remove =
        tx.prepare("DELETE FROM temp.tree WHERE path=?1 OR (path>?1||'/' AND path<?1||'0')")?;
    let mut cursor: Option<String> = None;
    let mut stalled = 0;
    loop {
        check_cancelled(cancel)?;
        let page = match provider.tree(root, cursor.as_deref()) {
            None => return Ok(false),
            Some(Ok(page)) => page,
            Some(Err(
                error @ (RemoteError::Cancelled
                | RemoteError::Authentication
                | RemoteError::RateLimited { .. }),
            )) => return Err(ScanError::Source(error)),
            // A large tree may be too much for the provider.
            Some(Err(_)) => return Ok(false),
        };
        if page.entries.len() > ENTRIES_PER_PAGE {
            return Ok(false);
        }
        stalled = if page.entries.is_empty() {
            stalled + 1
        } else {
            0
        };
        for entry in page.entries {
            let Some((parent, _)) = entry.path.rsplit_once('/') else {
                return Ok(false);
            };
            let Some(RemoteEntry { id, name, kind }) = entry.item else {
                remove.execute([&entry.path])?;
                continue;
            };
            if [&entry.path, &id, &name]
                .iter()
                .any(|key| key.is_empty() || key.len() > KEY_LIMIT)
            {
                return Ok(false);
            }
            let (kind, bytes) = stored(kind, sizes);
            let encoded = bytes.map(u64::to_be_bytes);
            insert.execute(params![
                entry.path,
                parent,
                id,
                name,
                kind,
                encoded,
                entry.unread
            ])?;
        }
        let Some(next) = page.next else {
            return Ok(true);
        };
        if next.is_empty()
            || next.len() > TREE_CURSOR_LIMIT
            || cursor.as_ref() == Some(&next)
            || stalled > EMPTY_PAGES
        {
            return Ok(false);
        }
        cursor = Some(next);
    }
}

/// Moves a gathered tree under the root, unless a folder is missing in it.
fn place_tree(tx: &Connection) -> Result<Option<Summary>, ScanError> {
    let orphans: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM temp.tree child
             LEFT JOIN temp.tree up ON up.path=child.parent AND up.kind=1
             WHERE child.parent<>'' AND up.id IS NULL)",
        [],
        |row| row.get(0),
    )?;
    if orphans {
        return Ok(None);
    }
    // The root holds number 1.
    tx.execute_batch(
        "INSERT INTO entries(id,remote,parent,name,kind,bytes,pending)
             SELECT child.id+1, child.remote, coalesce(up.id+1, 1), child.name, child.kind,
                    child.bytes, 2*child.unread
             FROM temp.tree child LEFT JOIN temp.tree up ON up.path=child.parent
             ORDER BY child.id;
         UPDATE entries SET pending=0 WHERE id=1;",
    )?;
    let mut summary = Summary::default();
    let mut query = tx.prepare("SELECT kind, bytes, unread FROM temp.tree")?;
    let mut rows = query.query([])?;
    while let Some(row) = rows.next()? {
        let bytes: Option<[u8; 8]> = row.get(1)?;
        summary.add(row.get(0)?, bytes.map(u64::from_be_bytes));
        summary.incomplete += row.get::<_, i64>(2)?;
    }
    Ok(Some(summary))
}

fn check_cancelled(cancel: &CancellationToken) -> Result<(), ScanError> {
    if cancel.is_cancelled() {
        return Err(ScanError::Source(RemoteError::Cancelled));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sortsize_core::storage_connectors::{Capabilities, Page, TreeEntry, TreePage};

    struct Fixture {
        calls: Vec<(String, Option<String>)>,
        result: Option<RemoteError>,
    }

    fn item(id: &str, name: &str, kind: RemoteKind) -> RemoteEntry {
        RemoteEntry {
            id: id.into(),
            name: name.into(),
            kind,
        }
    }

    impl RemoteSource for Fixture {
        fn capabilities(&self) -> Capabilities {
            Capabilities {
                logical_sizes: true,
            }
        }

        fn list(&mut self, folder: &str, cursor: Option<&str>) -> Result<Page, RemoteError> {
            self.calls.push((folder.into(), cursor.map(str::to_owned)));
            let (entries, next) = match (folder, cursor) {
                ("", None) => (
                    vec![
                        item("id:opaque-folder", "été", RemoteKind::Directory),
                        item("id:denied", "restricted", RemoteKind::Directory),
                    ],
                    Some("opaque-next"),
                ),
                ("", Some("opaque-next")) => (
                    vec![item(
                        "id:one",
                        "root.txt",
                        RemoteKind::File {
                            logical_bytes: Some(u64::MAX),
                        },
                    )],
                    None,
                ),
                ("id:opaque-folder", None) => (
                    vec![
                        item(
                            "id:zero",
                            "zero",
                            RemoteKind::File {
                                logical_bytes: Some(0),
                            },
                        ),
                        item(
                            "id:extra",
                            "one",
                            RemoteKind::File {
                                logical_bytes: Some(1),
                            },
                        ),
                        item(
                            "id:unknown",
                            "unknown",
                            RemoteKind::File {
                                logical_bytes: None,
                            },
                        ),
                    ],
                    None,
                ),
                ("id:denied", None) => {
                    return Err(self.result.unwrap_or(RemoteError::AccessDenied));
                }
                _ => panic!("unexpected listing"),
            };
            Ok(Page {
                entries,
                next: next.map(str::to_owned),
            })
        }
    }

    #[test]
    fn bounded_paging_partial_coverage_and_offline_reopen() {
        let directory = tempfile::tempdir().unwrap();
        let db = directory.path().join("remote.sqlite");
        let mut fixture = Fixture {
            calls: Vec::new(),
            result: None,
        };
        let mut store = Inventory::open(&db).unwrap();
        let cancel = CancellationToken::default();
        let summary = store.scan(&mut fixture, "", "Dropbox", &cancel).unwrap();
        assert_eq!(fixture.calls.len(), 4);
        assert!(
            fixture
                .calls
                .contains(&("".into(), Some("opaque-next".into())))
        );
        assert_eq!(summary.known_bytes, u128::from(u64::MAX) + 1);
        assert_eq!(
            (
                summary.files,
                summary.directories,
                summary.unknown,
                summary.incomplete
            ),
            (4, 2, 1, 1)
        );
        assert!(!summary.complete());
        drop(store);

        let store = Inventory::open(&db).unwrap();
        assert_eq!(store.summary().unwrap().unwrap().1, summary);
        assert_eq!(store.unread(8).unwrap(), ["restricted"]);
        let root = store.browse(None, 0).unwrap().unwrap();
        assert_eq!(root.folder, "Dropbox");
        assert_eq!(root.parent, None);
        assert_eq!(root.entries.len(), 3);
        let child = store.browse(Some("id:opaque-folder"), 0).unwrap().unwrap();
        assert_eq!(child.folder, "été");
        assert_eq!(child.parent.as_deref(), Some(""));
        assert_eq!(child.entries.len(), 3);
        assert!(child.entries.iter().any(|entry| entry.kind
            == RemoteKind::File {
                logical_bytes: None
            }));
    }

    #[test]
    fn unread_folders_are_named_from_the_root_after_an_interruption() {
        struct Nested;
        impl RemoteSource for Nested {
            fn capabilities(&self) -> Capabilities {
                Capabilities::default()
            }
            fn list(&mut self, folder: &str, _: Option<&str>) -> Result<Page, RemoteError> {
                let entries = match folder {
                    "/" => vec![
                        item("/a", "a", RemoteKind::Directory),
                        item("/b", "b", RemoteKind::Directory),
                    ],
                    "/a" => vec![
                        item("/a/x", "x", RemoteKind::Directory),
                        item("/a/y", "y", RemoteKind::Directory),
                    ],
                    "/b" => vec![],
                    "/a/x" => return Err(RemoteError::Unavailable),
                    _ => panic!("listed after the interruption"),
                };
                Ok(Page {
                    entries,
                    next: None,
                })
            }
        }
        let directory = tempfile::tempdir().unwrap();
        let mut store = Inventory::open(&directory.path().join("remote.sqlite")).unwrap();
        let cancel = CancellationToken::default();
        let summary = store.scan(&mut Nested, "/", "NAS", &cancel).unwrap();
        assert_eq!(summary.incomplete, 2);
        assert_eq!(store.unread(8).unwrap(), ["a/x", "a/y"]);
        assert_eq!(store.unread(1).unwrap(), ["a/x"]);
    }

    #[test]
    fn authentication_failure_and_cancel_do_not_replace_saved_inventory() {
        let directory = tempfile::tempdir().unwrap();
        let mut store = Inventory::open(&directory.path().join("remote.sqlite")).unwrap();
        let cancel = CancellationToken::default();
        let mut fixture = Fixture {
            calls: Vec::new(),
            result: None,
        };
        let saved = store.scan(&mut fixture, "", "original", &cancel).unwrap();
        fixture.result = Some(RemoteError::Authentication);
        assert!(matches!(
            store.scan(&mut fixture, "", "replacement", &cancel),
            Err(ScanError::Source(RemoteError::Authentication))
        ));
        assert_eq!(store.summary().unwrap().unwrap().1, saved);
        assert_eq!(store.browse(None, 0).unwrap().unwrap().folder, "original");

        cancel.cancel();
        let count = fixture.calls.len();
        assert!(matches!(
            store.scan(&mut fixture, "", "cancelled", &cancel),
            Err(ScanError::Source(RemoteError::Cancelled))
        ));
        assert_eq!(fixture.calls.len(), count);
        assert_eq!(store.browse(None, 0).unwrap().unwrap().folder, "original");
    }

    /// Answers with whole-tree pages first, then folder by folder.
    #[derive(Default)]
    struct Forest {
        pages: Vec<Result<Vec<TreeEntry>, RemoteError>>,
        asked: usize,
        folders: Vec<String>,
    }

    impl RemoteSource for Forest {
        fn capabilities(&self) -> Capabilities {
            Capabilities {
                logical_sizes: true,
            }
        }
        fn list(&mut self, folder: &str, _: Option<&str>) -> Result<Page, RemoteError> {
            self.folders.push(folder.into());
            let entries = match folder {
                "" => vec![item("id:a", "A", RemoteKind::Directory)],
                "id:a" => vec![item("id:f", "f", file(7))],
                _ => panic!("unexpected listing"),
            };
            Ok(Page {
                entries,
                next: None,
            })
        }
        fn tree(&mut self, _: &str, cursor: Option<&str>) -> Option<Result<TreePage, RemoteError>> {
            let expected = (self.asked > 0).then(|| self.asked.to_string());
            assert_eq!(cursor, expected.as_deref());
            self.asked += 1;
            let entries = self.pages.remove(0);
            let next = (!self.pages.is_empty()).then(|| self.asked.to_string());
            Some(entries.map(|entries| TreePage { entries, next }))
        }
    }

    fn file(bytes: u64) -> RemoteKind {
        RemoteKind::File {
            logical_bytes: Some(bytes),
        }
    }

    fn at(path: &str, id: &str, kind: RemoteKind) -> TreeEntry {
        TreeEntry {
            path: path.into(),
            item: Some(item(id, path.rsplit('/').next().unwrap(), kind)),
            unread: false,
        }
    }

    fn gone(path: &str) -> TreeEntry {
        TreeEntry {
            path: path.into(),
            item: None,
            unread: false,
        }
    }

    fn scan_forest(forest: &mut Forest) -> (tempfile::TempDir, Inventory, Summary) {
        let directory = tempfile::tempdir().unwrap();
        let mut store = Inventory::open(&directory.path().join("remote.sqlite")).unwrap();
        let summary = store
            .scan(forest, "", "Dropbox", &CancellationToken::default())
            .unwrap();
        (directory, store, summary)
    }

    #[test]
    fn a_whole_tree_is_placed_whatever_the_order_and_the_changes() {
        let hidden = TreeEntry {
            unread: true,
            ..at("/a/hidden", "id:hidden", RemoteKind::Directory)
        };
        let mut forest = Forest {
            pages: vec![
                Ok(vec![
                    // Before its folder, then changed, moved or removed.
                    at("/a/b/deep", "id:deep", file(10)),
                    at("/a/b/moved", "id:moved", file(5)),
                    at("/old", "id:old", RemoteKind::Directory),
                    at("/old/x/lost", "id:lost", file(99)),
                    at("/old/x", "id:x", RemoteKind::Directory),
                    // Same prefix as a removed folder, yet not below it.
                    at("/old-kept", "id:kept", file(1)),
                    at("/old0", "id:zero", file(1)),
                ]),
                Ok(vec![]),
                Ok(vec![
                    at("/a", "id:a", RemoteKind::Directory),
                    at("/a/b", "id:b", RemoteKind::Directory),
                    at("/a/b/deep", "id:deep", file(20)),
                    at("/moved", "id:moved", file(5)),
                    gone("/old"),
                    gone("/never-seen"),
                    hidden,
                ]),
            ],
            ..Forest::default()
        };
        let (_directory, store, summary) = scan_forest(&mut forest);
        assert_eq!((forest.asked, forest.folders.len()), (3, 0));
        assert_eq!(
            summary,
            Summary {
                known_bytes: 27,
                files: 4,
                directories: 3,
                unknown: 0,
                incomplete: 1,
            }
        );
        assert_eq!(store.summary().unwrap().unwrap(), (String::new(), summary));
        assert_eq!(store.unread(8).unwrap(), ["a/hidden"]);
        let root = store.browse(None, 0).unwrap().unwrap();
        let names: Vec<_> = root.entries.iter().map(|entry| &*entry.name).collect();
        assert_eq!(names, ["a", "moved", "old-kept", "old0"]);
        let folder = store.browse(Some("id:b"), 0).unwrap().unwrap();
        assert_eq!(folder.parent.as_deref(), Some("id:a"));
        assert_eq!(folder.entries.len(), 1);
        assert_eq!(folder.entries[0].kind, file(20));
    }

    #[test]
    fn folders_are_listed_one_by_one_when_the_tree_fails_or_does_not_hold() {
        let start = || Ok(vec![at("/a", "id:a", RemoteKind::Directory)]);
        for last in [
            Err(RemoteError::Unavailable),
            Err(RemoteError::InvalidResponse),
            // A file without its folder, then a place that is no path.
            Ok(vec![at("/missing/f", "id:f", file(7))]),
            Ok(vec![at("f", "id:f", file(7))]),
        ] {
            let mut forest = Forest {
                pages: vec![start(), last],
                ..Forest::default()
            };
            let (_directory, store, summary) = scan_forest(&mut forest);
            assert_eq!(forest.folders, ["", "id:a"]);
            assert!(summary.complete());
            assert_eq!(
                (summary.files, summary.directories, summary.known_bytes),
                (1, 1, 7)
            );
            assert_eq!(store.browse(None, 0).unwrap().unwrap().entries.len(), 1);
        }
    }

    #[test]
    fn a_tree_refused_midway_keeps_the_saved_inventory() {
        let mut saved = Forest {
            pages: vec![Ok(vec![at("/kept", "id:kept", file(3))])],
            ..Forest::default()
        };
        let (_directory, mut store, summary) = scan_forest(&mut saved);
        for refusal in [
            RemoteError::Authentication,
            RemoteError::Cancelled,
            RemoteError::RateLimited {
                retry_after_seconds: Some(900),
            },
        ] {
            let mut forest = Forest {
                pages: vec![Ok(vec![at("/new", "id:new", file(4))]), Err(refusal)],
                ..Forest::default()
            };
            assert!(matches!(
                store.scan(&mut forest, "", "Dropbox", &CancellationToken::default()),
                Err(ScanError::Source(error)) if error == refusal
            ));
            assert!(forest.folders.is_empty());
            assert_eq!(store.summary().unwrap().unwrap().1, summary);
            assert!(store.browse(Some("id:new"), 0).unwrap().is_none());
        }
    }
}
