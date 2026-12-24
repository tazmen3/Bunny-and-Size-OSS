//! Local files for read-only provider inventories. Provider IDs never become paths.
use crate::{CloudRow, units::Units};
use slint::{ModelRc, VecModel};
use sortsize_core::storage_connectors::RemoteKind;
use sortsize_store::remote_inventory::{Entry, Inventory, Summary};
use std::{
    fs,
    io::{Read, Write},
    path::Path,
};

#[derive(Debug)]
pub(super) struct Disk;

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
