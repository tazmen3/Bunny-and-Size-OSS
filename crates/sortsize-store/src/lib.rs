//! V0.5 storage primitives under qualification; not yet used by the scanner/UI.
pub mod codec;
pub mod direct;
pub mod direct_save;
pub mod direct_snapshot;
pub mod direct_tree;
pub mod inventory;
pub mod remote_inventory;
mod scan_metrics;
pub mod scan_trace;
pub use scan_metrics::report_scan_metrics;

use rusqlite::{Connection, OpenFlags, Result};
use std::{
    path::Path,
    sync::{Mutex, MutexGuard, TryLockError},
    time::Duration,
};

/// Try to take a mutex that only serializes work and guards no data.
/// A panic in a previous holder poisons it; with no state to repair, the
/// guard is recovered instead of refusing that work for the process lifetime.
/// `None` means another holder is active right now.
pub fn try_lock_unit(mutex: &Mutex<()>) -> Option<MutexGuard<'_, ()>> {
    match mutex.try_lock() {
        Ok(guard) => Some(guard),
        Err(TryLockError::Poisoned(poisoned)) => Some(poisoned.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Durability {
    Reconstructible,
    Retained,
}

/// One owner opens a local database. Authorization/lifecycle belongs to L02/L12.
/// No source path is acquired here. Callers must supply an owned local store.
pub fn open(path: &Path, durability: Durability) -> Result<Connection> {
    open_with_vfs(path, durability, None)
}
pub(crate) fn open_with_vfs(
    path: &Path,
    durability: Durability,
    vfs: Option<&str>,
) -> Result<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
        | OpenFlags::SQLITE_OPEN_CREATE
        | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let db = if let Some(vfs) = vfs {
        Connection::open_with_flags_and_vfs(path, flags, vfs)?
    } else {
        Connection::open_with_flags(path, flags)?
    };
    db.busy_timeout(Duration::from_millis(100))?;
    db.execute_batch("PRAGMA foreign_keys=ON; PRAGMA trusted_schema=OFF; PRAGMA journal_mode=WAL; PRAGMA mmap_size=0; PRAGMA cache_size=-8192; PRAGMA temp_store=FILE; PRAGMA wal_autocheckpoint=1000;")?;
    db.pragma_update(
        None,
        "synchronous",
        match durability {
            Durability::Reconstructible => "NORMAL",
            Durability::Retained => "FULL",
        },
    )?;
    Ok(db)
}

/// Qualification schema, deliberately versioned separately from the eventual
/// product schema. BLOB IDs retain the whole u64 domain; unknown size is NULL.
pub const QUALIFICATION_SCHEMA: &str = include_str!("qualification.sql");

pub mod scheduler;

/// Create a file symlink for a test scenario. Windows refuses it to accounts
/// without the symbolic-link privilege (os error 1314, Developer Mode off).
/// The scenario is then reported as skipped instead of failing the suite
/// (R03); any other error still fails the test.
#[cfg(test)]
pub(crate) fn test_file_symlink(target: &Path, link: &Path, scenario: &str) -> bool {
    #[cfg(unix)]
    let result = std::os::unix::fs::symlink(target, link);
    #[cfg(windows)]
    let result = std::os::windows::fs::symlink_file(target, link);
    match result {
        Ok(()) => true,
        Err(error) if cfg!(windows) && error.raw_os_error() == Some(1314) => {
            eprintln!(
                "SKIPPED {scenario}: this account cannot create symbolic links (os error 1314)"
            );
            false
        }
        Err(error) => panic!("cannot create the test symlink for {scenario}: {error}"),
    }
}

#[cfg(test)]
mod unit_lock_tests {
    use super::try_lock_unit;
    use std::sync::Mutex;

    #[test]
    fn poisoned_unit_lock_is_recovered_and_busy_lock_is_refused() {
        let lock = Mutex::new(());
        let _ = std::panic::catch_unwind(|| {
            let _held = lock.lock().unwrap();
            panic!("holder failed");
        });
        assert!(lock.is_poisoned());
        let recovered = try_lock_unit(&lock).expect("poison must not block the work");
        assert!(
            try_lock_unit(&lock).is_none(),
            "a live holder still excludes others"
        );
        drop(recovered);
        assert!(try_lock_unit(&lock).is_some());
    }
}
