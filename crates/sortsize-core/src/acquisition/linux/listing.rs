//! Mount evidence shared by the entries of one open listing.
use super::{Boundary, Guard, denied, gvfs_scope, parse};
use std::{
    fs::File,
    io::{self, Seek},
    os::{fd::AsRawFd, unix::fs::MetadataExt},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// Bounds of one reading. The kernel reports mounts, unmounts and remounts to
/// `poll`, but not the rename of a parent directory, which moves a mount point
/// too. A silent `poll` therefore never extends a reading past these bounds.
/// Two checks per entry: 32 entries.
const MAX_CHECKS: u32 = 64;
const MAX_AGE: Duration = Duration::from_millis(100);

/// The table is read when the listing opens, then again on a kernel event, at
/// the bounds above, or when an entry is not on the device of its directory.
pub(crate) struct ListingScope {
    source: File,
    directory: PathBuf,
    device: Option<u64>,
    table: Vec<Boundary>,
    checks: u32,
    read_at: Instant,
}

impl ListingScope {
    pub(in crate::acquisition) fn open(guard: &Guard, directory: &Path) -> io::Result<Self> {
        Self::open_source(File::open("/proc/self/mountinfo")?, guard, directory)
    }

    fn open_source(source: File, guard: &Guard, directory: &Path) -> io::Result<Self> {
        let mut scope = Self {
            source,
            directory: directory.to_owned(),
            device: None,
            table: Vec::new(),
            checks: 0,
            read_at: Instant::now(),
        };
        scope.read(guard)?;
        guard.authorize_in(&scope.table, directory)?;
        Ok(scope)
    }

    /// Device of the directory itself, observed after `open`.
    pub(crate) fn set_directory(&mut self, metadata: &std::fs::Metadata) {
        self.device = Some(metadata.dev());
    }

    pub(in crate::acquisition) fn authorize(
        &mut self,
        guard: &Guard,
        path: &Path,
    ) -> io::Result<()> {
        // The table keeps only the mounts that matter to direct children.
        if path.parent() != Some(&self.directory) {
            return Err(denied());
        }
        // Poll first: an event during the reading stays pending for the next.
        if self.changed() || self.checks >= MAX_CHECKS || self.read_at.elapsed() >= MAX_AGE {
            self.read(guard)?;
        }
        self.checks += 1;
        guard.authorize_in(&self.table, path)
    }

    /// Metadata from another device means a mount point: never trust an older
    /// reading for it.
    pub(in crate::acquisition) fn confirm(
        &mut self,
        guard: &Guard,
        path: &Path,
        metadata: &std::fs::Metadata,
    ) -> io::Result<()> {
        if self.device == Some(metadata.dev()) {
            return Ok(());
        }
        self.read(guard)?;
        guard.authorize_in(&self.table, path)
    }

    fn changed(&self) -> bool {
        let mut poll = libc::pollfd {
            fd: self.source.as_raw_fd(),
            events: libc::POLLPRI,
            revents: 0,
        };
        // SAFETY: one live pollfd for an open descriptor, without waiting.
        // A failure counts as a change.
        unsafe { libc::poll(&mut poll, 1, 0) != 0 }
    }

    fn read(&mut self, guard: &Guard) -> io::Result<()> {
        // A failed reading must leave nothing to authorize with.
        self.table.clear();
        self.read_at = Instant::now();
        self.source.rewind()?;
        let mut table = parse(&super::read_table(&mut self.source)?)?;
        gvfs_scope(&table, guard.root())?;
        table.retain(|m| {
            self.directory.starts_with(&m.path) || m.path.parent() == Some(&self.directory)
        });
        self.table = table;
        self.checks = 0;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
