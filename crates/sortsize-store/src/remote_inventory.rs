//! SQLite inventories of remote listings, keyed by opaque provider IDs.
use crate::{Durability, inventory::Error};
use rusqlite::{Connection, OptionalExtension, params};
use sortsize_core::{
    CancellationToken,
    storage_connectors::{RemoteError, RemoteKind, RemoteSource},
};
use std::path::Path;

const FOLDER: i64 = 1;
const FILE: i64 = 2;
const UNKNOWN: i64 = 3;
const KEY_LIMIT: usize = 32768;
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

    /// Lists folders incrementally. The pending queue lives on disk. Cancellation,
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
        let mut summary = Summary::default();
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
                if page.entries.len() > 4096 {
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
                    let (kind, bytes) = match child.kind {
                        RemoteKind::Directory => (FOLDER, None),
                        RemoteKind::File { logical_bytes } => {
                            (FILE, logical_bytes.filter(|_| sizes))
                        }
                        RemoteKind::Unavailable => (UNKNOWN, None),
                    };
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
                    match kind {
                        FOLDER => summary.directories += 1,
                        FILE => {
                            summary.files += 1;
                            if let Some(bytes) = bytes {
                                summary.known_bytes += u128::from(bytes);
                            } else {
                                summary.unknown += 1;
                            }
                        }
                        _ => summary.unknown += 1,
                    }
                }
                let Some(next) = page.next else { break };
                stalled = if added { 0 } else { stalled + 1 };
                if next.is_empty()
                    || next.len() > KEY_LIMIT
                    || cursor.as_ref() == Some(&next)
                    || stalled > 32
                {
                    summary.incomplete += 1;
                    break;
                }
                cursor = Some(next);
            }
            tx.execute("UPDATE entries SET pending=0 WHERE id=?1", [parent])?;
            if interrupted {
                summary.incomplete +=
                    tx.execute("UPDATE entries SET pending=0 WHERE pending=1", [])? as i64;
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

fn check_cancelled(cancel: &CancellationToken) -> Result<(), ScanError> {
    if cancel.is_cancelled() {
        return Err(ScanError::Source(RemoteError::Cancelled));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sortsize_core::storage_connectors::{Capabilities, Page, RemoteEntry};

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
}
