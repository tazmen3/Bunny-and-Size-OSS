//! Local files for read-only provider inventories. Provider IDs never become paths.
use crate::{CloudRow, units::Units};
use slint::{ModelRc, VecModel};
use sortsize_core::storage_connectors::{
    Capabilities, Page, RemoteError, RemoteKind, RemoteSource, TreePage,
};
use sortsize_store::remote_inventory::{Entry, Inventory, Summary};
use std::{
    fs,
    io::{Read, Write},
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};

#[derive(Debug)]
pub(super) struct Disk;

/// Counts what a provider returns, so that a long scan shows its progress.
pub(super) struct Counted<'a, S> {
    pub(super) source: &'a mut S,
    pub(super) seen: &'a AtomicU64,
}

impl<S: RemoteSource> RemoteSource for Counted<'_, S> {
    fn capabilities(&self) -> Capabilities {
        self.source.capabilities()
    }

    fn list(&mut self, folder: &str, cursor: Option<&str>) -> Result<Page, RemoteError> {
        let page = self.source.list(folder, cursor)?;
        self.seen
            .fetch_add(page.entries.len() as u64, Ordering::Relaxed);
        Ok(page)
    }

    fn tree(&mut self, root: &str, cursor: Option<&str>) -> Option<Result<TreePage, RemoteError>> {
        let page = self.source.tree(root, cursor)?;
        match &page {
            Ok(page) => {
                self.seen
                    .fetch_add(page.entries.len() as u64, Ordering::Relaxed);
            }
            // Folders may be listed one by one from here: count them again.
            Err(_) => self.seen.store(0, Ordering::Relaxed),
        }
        Some(page)
    }
}

pub(super) fn valid_namespace(namespace: &str) -> bool {
    namespace.len() == 64 && namespace.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub(super) fn inventory(directory: &Path, namespace: &str) -> Result<Inventory, Disk> {
    if !valid_namespace(namespace) {
        return Err(Disk);
    }
    fs::create_dir_all(directory).map_err(|_| Disk)?;
    let path = directory.join(format!("{namespace}.sqlite"));
    if !path.exists() {
        let empty = tempfile::NamedTempFile::new_in(directory).map_err(|_| Disk)?;
        match empty.persist_noclobber(&path) {
            Ok(_) => {}
            Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(_) => return Err(Disk),
        }
    }
    Inventory::open(&path).map_err(|_| Disk)
}

pub(super) fn saved_namespace(directory: &Path) -> Result<Option<String>, Disk> {
    let path = directory.join("last-source");
    match fs::File::open(path) {
        Ok(file) => {
            let mut namespace = String::new();
            file.take(65)
                .read_to_string(&mut namespace)
                .map_err(|_| Disk)?;
            if !valid_namespace(&namespace) {
                return Err(Disk);
            }
            Ok(Some(namespace))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(Disk),
    }
}

pub(super) fn write_setting(directory: &Path, name: &str, value: &str) -> Result<(), Disk> {
    fs::create_dir_all(directory).map_err(|_| Disk)?;
    let mut file = tempfile::NamedTempFile::new_in(directory).map_err(|_| Disk)?;
    file.write_all(value.as_bytes()).map_err(|_| Disk)?;
    file.as_file().sync_all().map_err(|_| Disk)?;
    file.persist(directory.join(name)).map_err(|_| Disk)?;
    Ok(())
}

pub(super) fn measurement(summary: Option<Summary>, units: Units) -> String {
    summary.map_or_else(String::new, |summary| {
        let coverage = if summary.complete() {
            tr!("Complete")
        } else {
            tr!("Partial")
        };
        let size = u64::try_from(summary.known_bytes).map_or_else(
            |_| tr_format!("{} bytes", summary.known_bytes),
            |bytes| units.format_file(bytes),
        );
        let mut text = tr_format!(
            "Saved inventory · {} · {} known · {} files · {} folders",
            coverage,
            size,
            summary.files,
            summary.directories
        );
        if !summary.complete() {
            text.push_str(" · ");
            text.push_str(&tr_format!(
                "Incomplete listings: {} · Unknown entries: {}",
                summary.incomplete,
                summary.unknown
            ));
        }
        text
    })
}

/// Names the first folders that were not read, so that a partial total can be explained.
pub(super) fn with_unread(mut text: String, names: &[String]) -> String {
    const SHOWN: usize = 5;
    if !names.is_empty() {
        let mut list = names[..names.len().min(SHOWN)].join(", ");
        if names.len() > SHOWN {
            list.push_str(", …");
        }
        text.push('\n');
        text.push_str(&tr_format!("Folders not read: {}", list));
    }
    text
}

/// One more than shown, to know whether the list is cut.
pub(super) const UNREAD_LIMIT: u32 = 6;

pub(super) fn rows(rows: &[Entry], units: Units) -> ModelRc<CloudRow> {
    let rows_model = rows
        .iter()
        .map(|entry| CloudRow {
            name: entry.name.as_str().into(),
            folder: entry.kind == RemoteKind::Directory,
            size: match entry.kind {
                RemoteKind::Directory => String::new(),
                RemoteKind::File {
                    logical_bytes: Some(bytes),
                } => units.format_file(bytes),
                _ => tr!("Unavailable").into(),
            }
            .into(),
        })
        .collect::<Vec<_>>();
    ModelRc::new(VecModel::from(rows_model))
}
