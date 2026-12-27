//! R10: leftovers of earlier processes in the working folder (ADR 0098).
//!
//! Temporary folders of the working folder are removed by `Drop`. A forced
//! stop leaves them behind indefinitely. This module lists them, with their
//! size, and removes them only on an explicit request that names each one.
//!
//! A leftover is a direct child of the working folder whose name carries a
//! known temporary prefix, or a `.pending-snapshot-` folder of a single-scan
//! catalogue inside it. Two rules keep live data out of the list:
//!
//! - each desktop process holds an exclusive lock file in `activity-v1` for
//!   as long as it runs ([`Workspace::hold_activity`]). If another process
//!   holds one, nothing is listed: its folders cannot be told apart;
//! - a folder created after this process took its hold is its own, even
//!   if its `Drop` has not run yet.
//!
//! Persistent data (catalogues, retained repositories, the receipt) never
//! carries these prefixes. Symbolic links and reparse points are never
//! followed nor removed.
use super::{Error, Workspace, lifecycle};
use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{self, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

const ACTIVITY: &str = "activity-v1";
const JOURNAL: &str = "residues-v1.log";
const JOURNAL_BYTES: u64 = 1024 * 1024;
/// Entries visited per leftover before its size becomes a lower bound.
const MAX_VISITED: u64 = 200_000;

/// Prefixes of the temporary folders created in the working folder root.
const ROOT_PREFIXES: &[&str] = &["bunny-", "snapshot-reference-"];
/// Staging folders of the single-scan catalogues, inside the working folder.
const STAGING_PREFIX: &str = ".pending-snapshot-";
const STAGING_PARENT_SUFFIX: &str = "-single-scans";

/// This process's holds: working folder, lock file and the time it was taken.
static HOLDS: Mutex<Vec<(PathBuf, File, SystemTime)>> = Mutex::new(Vec::new());

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Residue {
    pub path: PathBuf,
    /// Logical bytes of the files below, symbolic links not followed.
    pub bytes: u64,
    /// The size is a lower bound: an entry could not be read or the walk
    /// stopped at its bound.
    pub partial: bool,
    /// Last modification of the folder itself, when known.
    pub modified: Option<SystemTime>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Residues {
    /// Another running process uses this working folder: nothing is listed.
    Busy,
    Found(Vec<Residue>),
}

impl Residues {
    pub fn items(&self) -> &[Residue] {
        match self {
            Self::Busy => &[],
            Self::Found(items) => items,
        }
    }

    /// Sum of the sizes, and whether one of them is a lower bound.
    pub fn bytes(&self) -> (u64, bool) {
        self.items().iter().fold((0, false), |(sum, partial), r| {
            (sum.saturating_add(r.bytes), partial || r.partial)
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Cleaned {
    pub removed: usize,
    pub bytes: u64,
    /// Listed folders that were kept: changed, gone, or not removable.
    pub kept: usize,
}

impl Workspace {
    /// Marks this working folder as used by this process until it exits. The
    /// first hold of a folder fixes the time after which its new folders
    /// belong to this process. Later calls are free.
    pub fn hold_activity(&self) -> crate::inventory::Result<()> {
        let mut holds = HOLDS.lock().unwrap();
        if holds.iter().any(|(root, _, _)| root == &self.root) {
            return Ok(());
        }
        let directory = self.root.join(ACTIVITY);
        match lifecycle::private_directory(&directory) {
            Ok(()) => {}
            Err(Error::Io(error)) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
        lifecycle::check_directory(&directory)?;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let path = directory.join(format!("{}-{nanos:x}.lock", std::process::id()));
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)?;
        file.try_lock()
            .map_err(|_| Error::Contract("activity lock unavailable"))?;
        holds.push((self.root.clone(), file, SystemTime::now()));
        Ok(())
    }

    /// Lists the leftovers of earlier processes. Removes the lock files of
    /// processes that ended without doing it. Never removes anything else.
    pub fn residues(&self) -> crate::inventory::Result<Residues> {
        if other_process_active(&self.root)? {
            return Ok(Residues::Busy);
        }
        let since = self.held_since();
        let mut found = Vec::new();
        for path in candidates(&self.root)? {
            let Some(created) = folder_time(&path) else {
                continue;
            };
            if since.is_some_and(|since| created >= since) {
                continue;
            }
            let (bytes, partial) = measure(&path);
            found.push(Residue {
                modified: fs::symlink_metadata(&path).and_then(|m| m.modified()).ok(),
                path,
                bytes,
                partial,
            });
        }
        found.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(Residues::Found(found))
    }

    /// Removes the listed leftovers after checking each one again: still a
    /// leftover of this working folder, unchanged since it was listed, and
    /// no other process active. Each request is journaled without paths.
    pub fn clean_residues(&self, listed: &[Residue]) -> crate::inventory::Result<Cleaned> {
        let journal = Journal::open(&self.root.join(JOURNAL))?;
        journal.record(&format!("request {}", listed.len()))?;
        let result = (|| {
            if other_process_active(&self.root)? {
                return Err(Error::Contract("another process uses the working folder"));
            }
            let current = match self.residues()? {
                Residues::Found(items) => items,
                Residues::Busy => {
                    return Err(Error::Contract("another process uses the working folder"));
                }
            };
            let mut cleaned = Cleaned::default();
            for item in listed {
                let still = current
                    .iter()
                    .find(|c| c.path == item.path)
                    .filter(|c| c.modified == item.modified);
                match still {
                    Some(c) if fs::remove_dir_all(&c.path).is_ok() => {
                        cleaned.removed += 1;
                        cleaned.bytes = cleaned.bytes.saturating_add(c.bytes);
                    }
                    _ => cleaned.kept += 1,
                }
            }
            Ok(cleaned)
        })();
        let outcome = match &result {
            Ok(c) => format!(
                "done removed={} kept={} bytes={}",
                c.removed, c.kept, c.bytes
            ),
            Err(_) => "refused".to_owned(),
        };
        let recorded = journal.record(&outcome);
        let cleaned = result?;
        recorded?;
        Ok(cleaned)
    }

    fn held_since(&self) -> Option<SystemTime> {
        HOLDS
            .lock()
            .unwrap()
            .iter()
            .find(|(root, _, _)| root == &self.root)
            .map(|(_, _, since)| *since)
    }
}

/// Another process holds a lock file. Stale lock files, whose process
/// ended, are removed on the way.
fn other_process_active(own_root: &Path) -> crate::inventory::Result<bool> {
    let directory = own_root.join(ACTIVITY);
    let entries = match fs::read_dir(&directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    let holds = HOLDS.lock().unwrap();
    let own: HashMap<_, _> = holds
        .iter()
        .filter(|(root, _, _)| root == own_root)
        .filter_map(|(_, file, _)| identity(file).map(|id| (id, ())))
        .collect();
    let mut active = false;
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if !entry.file_type()?.is_file()
            || path.extension().and_then(|e| e.to_str()) != Some("lock")
        {
            continue;
        }
        let Ok(file) = OpenOptions::new().read(true).write(true).open(&path) else {
            active = true;
            continue;
        };
        if identity(&file).is_some_and(|id| own.contains_key(&id)) {
            continue;
        }
        match file.try_lock() {
            Ok(()) => {
                // Its process ended: the lock file is a leftover itself.
                drop(file);
                let _ = fs::remove_file(&path);
            }
            Err(_) => active = true,
        }
    }
    Ok(active)
}

/// Waits, at most `limit`, until the threads of this process have removed
/// the temporary folders it created. A process that exits at once stops them
/// halfway and leaves the folders to the next session. Returns whether none
/// is left. Another process using the same folder ends the wait: its own
/// folders cannot be told apart.
pub fn wait_for_own_folders(limit: std::time::Duration) -> bool {
    let holds: Vec<_> = HOLDS
        .lock()
        .unwrap()
        .iter()
        .map(|(root, _, since)| (root.clone(), *since))
        .collect();
    let deadline = std::time::Instant::now() + limit;
    holds
        .iter()
        .all(|(root, since)| own_folders_gone(root, *since, deadline))
}

fn own_folders_gone(root: &Path, since: SystemTime, deadline: std::time::Instant) -> bool {
    loop {
        let left = candidates(root).is_ok_and(|paths| {
            paths
                .iter()
                .any(|path| folder_time(path).is_some_and(|created| created >= since))
        });
        if !left {
            return true;
        }
        if std::time::Instant::now() >= deadline || !matches!(other_process_active(root), Ok(false))
        {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// Folders that carry a temporary prefix, never through a link.
fn candidates(root: &Path) -> io::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !is_plain_directory(&entry.path()) {
            continue;
        }
        if ROOT_PREFIXES.iter().any(|p| name.starts_with(p)) {
            found.push(entry.path());
        } else if name.ends_with(STAGING_PARENT_SUFFIX) {
            for inner in fs::read_dir(entry.path())? {
                let inner = inner?;
                let inner_name = inner.file_name();
                if inner_name
                    .to_str()
                    .is_some_and(|n| n.starts_with(STAGING_PREFIX))
                    && is_plain_directory(&inner.path())
                {
                    found.push(inner.path());
                }
            }
        }
    }
    Ok(found)
}

fn is_plain_directory(path: &Path) -> bool {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return false;
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    metadata.is_dir() && !metadata.file_type().is_symlink()
}

/// Creation time where the platform records it, else the modification.
fn folder_time(path: &Path) -> Option<SystemTime> {
    let metadata = fs::symlink_metadata(path).ok()?;
    metadata.created().or_else(|_| metadata.modified()).ok()
}

/// Logical size below `path`, links not followed, bounded walk.
fn measure(path: &Path) -> (u64, bool) {
    let mut stack = vec![path.to_owned()];
    let (mut bytes, mut partial, mut visited) = (0u64, false, 0u64);
    while let Some(directory) = stack.pop() {
        let Ok(entries) = fs::read_dir(&directory) else {
            partial = true;
            continue;
        };
        for entry in entries {
            visited += 1;
            if visited > MAX_VISITED {
                return (bytes, true);
            }
            let Ok(entry) = entry else {
                partial = true;
                continue;
            };
            match entry.file_type() {
                Ok(t) if t.is_dir() => stack.push(entry.path()),
                Ok(t) if t.is_file() => match entry.metadata() {
                    Ok(m) => bytes = bytes.saturating_add(m.len()),
                    Err(_) => partial = true,
                },
                Ok(_) => {}
                Err(_) => partial = true,
            }
        }
    }
    (bytes, partial)
}

/// Native identity of an open file, to recognize this process's own locks.
fn identity(file: &File) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let m = file.metadata().ok()?;
        Some((m.dev(), m.ino()))
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
        };
        let mut info = std::mem::MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::uninit();
        // SAFETY: live handle and exact initialized-on-success output structure.
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) } == 0 {
            return None;
        }
        let info = unsafe { info.assume_init() };
        Some((
            u64::from(info.dwVolumeSerialNumber),
            (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
        ))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = file;
        None
    }
}

/// Journal of cleanup requests: time, process and outcome, never paths.
struct Journal {
    file: File,
}

impl Journal {
    fn open(path: &Path) -> crate::inventory::Result<Self> {
        match fs::symlink_metadata(path) {
            Ok(m) if !m.is_file() || m.file_type().is_symlink() => {
                return Err(Error::Contract("residue journal is not a regular file"));
            }
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        Ok(Self { file })
    }

    fn record(&self, outcome: &str) -> crate::inventory::Result<()> {
        let mut file = &self.file;
        file.lock()?;
        let result = (|| {
            if file.metadata()?.len() > JOURNAL_BYTES - 128 {
                file.set_len(0)?;
            }
            file.seek(SeekFrom::End(0))?;
            let millis = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis();
            writeln!(file, "{millis} {} {outcome}", std::process::id())?;
            file.sync_data()
        })();
        let unlocked = file.unlock();
        Ok(result.and(unlocked)?)
    }
}

#[cfg(all(test, any(windows, target_os = "linux")))]
mod tests {
    use super::*;

    fn folder(path: &Path, bytes: usize) {
        fs::create_dir_all(path).unwrap();
        fs::write(path.join("data"), vec![0; bytes]).unwrap();
    }

    #[test]
    fn waits_for_its_own_folders_and_never_for_older_ones() {
        let fixture = tempfile::tempdir().unwrap();
        let work = Workspace::open(fixture.path(), true).unwrap();
        folder(&work.path().join("bunny-direct-view-old"), 1);
        std::thread::sleep(std::time::Duration::from_millis(50));
        work.hold_activity().unwrap();
        let since = work.held_since().unwrap();
        let after = |ms| std::time::Instant::now() + std::time::Duration::from_millis(ms);
        assert!(own_folders_gone(work.path(), since, after(0)));
        std::thread::sleep(std::time::Duration::from_millis(50));
        let own = work.temporary("bunny-direct-view-").unwrap();
        assert!(!own_folders_gone(work.path(), since, after(60)));
        let closing = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(150));
            drop(own);
        });
        assert!(own_folders_gone(work.path(), since, after(10_000)));
        closing.join().unwrap();
        assert!(work.path().join("bunny-direct-view-old").exists());
    }

    #[test]
    fn lists_only_leftovers_and_cleans_on_explicit_request() {
        let fixture = tempfile::tempdir().unwrap();
        let work = Workspace::open(fixture.path(), true).unwrap();
        let root = work.path().to_owned();
        let scans = root.join("inventories-v1-single-scans");
        folder(&root.join("bunny-direct-view-old"), 100);
        folder(&root.join("snapshot-reference-old"), 50);
        folder(&scans.join(".pending-snapshot-old"), 30);
        folder(&scans.join("kept-catalogue"), 7);
        folder(&root.join("inventories-v1"), 9);
        fs::write(root.join("bunny-file-not-folder"), [0; 3]).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(fixture.path(), root.join("bunny-link")).unwrap();
        // Folders of the past; this process holds the folder from now on.
        std::thread::sleep(std::time::Duration::from_millis(20));
        work.hold_activity().unwrap();
        work.hold_activity().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        folder(&root.join("bunny-direct-view-mine"), 1);

        let residues = work.residues().unwrap();
        let names: Vec<_> = residues
            .items()
            .iter()
            .map(|r| r.path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            [
                "bunny-direct-view-old",
                ".pending-snapshot-old",
                "snapshot-reference-old"
            ]
        );
        assert_eq!(residues.bytes(), (180, false));

        // A listed folder that changed afterwards is kept.
        let mut listed = residues.items().to_vec();
        listed[2].modified = Some(UNIX_EPOCH);
        assert!(listed[2].path.ends_with("snapshot-reference-old"));
        let cleaned = work.clean_residues(&listed).unwrap();
        assert_eq!((cleaned.removed, cleaned.kept, cleaned.bytes), (2, 1, 130));
        assert!(root.join("snapshot-reference-old").exists());
        assert!(root.join("bunny-direct-view-mine").exists());
        assert!(scans.join("kept-catalogue").exists());
        assert!(root.join("inventories-v1").exists());
        assert!(root.join("bunny-file-not-folder").exists());
        assert!(fixture.path().exists());
        let journal = fs::read_to_string(root.join(JOURNAL)).unwrap();
        assert!(journal.contains("request 3") && journal.contains("removed=2 kept=1"));
        assert!(!journal.contains("snapshot-reference"));
    }

    #[test]
    fn another_live_process_blocks_listing_and_a_dead_one_does_not() {
        let fixture = tempfile::tempdir().unwrap();
        let work = Workspace::open(fixture.path(), true).unwrap();
        let root = work.path().to_owned();
        folder(&root.join("bunny-generations-old"), 10);
        let activity = root.join(ACTIVITY);
        fs::create_dir_all(&activity).unwrap();
        // Lock held by another open file: another process for this one.
        let other = activity.join("4242-1.lock");
        let held = File::create(&other).unwrap();
        held.lock().unwrap();
        assert_eq!(work.residues().unwrap(), Residues::Busy);
        assert!(work.clean_residues(&[]).is_err());
        assert!(root.join("bunny-generations-old").exists());
        // Its process ended: the lock file goes, the leftover is listed.
        drop(held);
        assert_eq!(work.residues().unwrap().items().len(), 1);
        assert!(!other.exists());
    }
}
