//! Background acquisition and exact verification for Android document sources.

use crate::android_folders::{Found, read_folders};
use crate::android_inventory::{Entry, Inventory, Measure};
use crate::android_platform::{Bridge, Document, PlatformError, Selection};
use sha2::{Digest, Sha256};
use std::io::{ErrorKind, Read};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

/// Measured on an SM-X710 tablet with 20,000 files: reading takes 17 s one
/// folder at a time, 6 s with four and 4.4 s with eight.
const FOLDERS_AT_A_TIME: usize = 4;

#[derive(Default)]
pub(super) struct Progress {
    pub cancelled: AtomicBool,
    pub processed: AtomicU64,
}

pub(super) enum JobError {
    Cancelled,
    Message(String),
    /// An Android storage error, shown in the tablet's language.
    Platform(PlatformError),
}

impl JobError {
    pub fn from_error(error: impl std::fmt::Display) -> Self {
        Self::Message(error.to_string())
    }

    pub fn from_platform(error: PlatformError) -> Self {
        match error {
            PlatformError::Cancelled => Self::Cancelled,
            error => Self::Platform(error),
        }
    }
}

type Result<T> = std::result::Result<T, JobError>;

/// How a scan ended, errors aside.
pub(super) enum Scan {
    Finished(Measure),
    /// Cancelled: the unfinished measure is kept, ready to be resumed.
    Stopped(i64),
}

pub(super) fn acquire(
    inventory: &Inventory,
    bridge: &Bridge,
    source: &Selection,
    progress: &Progress,
) -> Result<Scan> {
    let id = inventory
        .begin(&source.tree_uri, &source.document_id, &source.title)
        .map_err(JobError::from_error)?;
    run(inventory, id, bridge, source, progress)
}

/// Read the folders that a cancelled scan had left.
pub(super) fn resume(
    inventory: &Inventory,
    measure: i64,
    bridge: &Bridge,
    source: &Selection,
    progress: &Progress,
) -> Result<Scan> {
    // Without this check, a disconnected drive would turn every remaining
    // folder into an unreadable one. The measure stays ready for another try.
    match bridge.document(source, &source.document_id) {
        Ok(_) => {}
        Err(PlatformError::Cancelled) => return Ok(Scan::Stopped(measure)),
        Err(error) => return Err(JobError::from_platform(error)),
    }
    inventory.resume(measure).map_err(JobError::from_error)?;
    let found = inventory.found(measure).map_err(JobError::from_error)?;
    progress.processed.store(found, Relaxed);
    run(inventory, measure, bridge, source, progress)
}

fn run(
    inventory: &Inventory,
    measure: i64,
    bridge: &Bridge,
    source: &Selection,
    progress: &Progress,
) -> Result<Scan> {
    match collect(inventory, measure, bridge, source, progress) {
        Ok(finished) => Ok(Scan::Finished(finished)),
        Err(JobError::Cancelled) => Ok(Scan::Stopped(measure)),
        Err(error) => {
            let _ = inventory.abort(measure);
            Err(error)
        }
    }
}

fn collect(
    inventory: &Inventory,
    measure: i64,
    bridge: &Bridge,
    source: &Selection,
    progress: &Progress,
) -> Result<Measure> {
    let mut last = 0;
    read_folders(
        FOLDERS_AT_A_TIME,
        || {
            check_cancelled(progress)?;
            let next = inventory
                .next_directory(measure, last)
                .map_err(JobError::from_error)?;
            Ok(next.map(|(sequence, parent)| {
                last = sequence;
                parent
            }))
        },
        |parent, send| bridge.visit_children(source, parent, |batch| send(batch.to_vec())),
        |found| {
            check_cancelled(progress)
                .and_then(|()| store(inventory, measure, source, progress, found))
                .inspect_err(|_| {
                    // Do not wait for the answers to the other requests.
                    let _ = bridge.cancel_operations();
                })
        },
    )?;
    check_cancelled(progress)?;
    inventory
        .finish_cancellable(measure, || progress.cancelled.load(Relaxed))
        .map_err(|error| {
            if progress.cancelled.load(Relaxed) {
                JobError::Cancelled
            } else {
                JobError::from_error(error)
            }
        })
}

/// Record one batch or the end of a folder.
fn store(
    inventory: &Inventory,
    measure: i64,
    source: &Selection,
    progress: &Progress,
    found: Found<String, Vec<Document>, PlatformError>,
) -> Result<()> {
    match found {
        Found::Batch(parent, batch) => {
            let entries: Vec<_> = batch
                .into_iter()
                .map(|child| Entry {
                    document_id: child.id,
                    parent_id: Some(parent.clone()),
                    name: child.title,
                    directory: child.is_directory,
                    bytes: child.bytes,
                    modified_ms: child.modified_ms,
                })
                .collect();
            inventory
                .add_entries(measure, &entries)
                .map_err(JobError::from_error)?;
            progress.processed.fetch_add(entries.len() as u64, Relaxed);
            Ok(())
        }
        Found::End(parent, result) => {
            let readable = match result {
                Ok(()) => true,
                Err(error) if parent != source.document_id && error.is_recoverable() => false,
                Err(error) => return Err(JobError::from_platform(error)),
            };
            inventory
                .complete_directory(measure, &parent, readable)
                .map_err(JobError::from_error)
        }
    }
}

pub(super) fn verify_duplicates(
    inventory: &Inventory,
    measure: &Measure,
    bridge: &Bridge,
    source: &Selection,
    progress: &Progress,
) -> Result<u64> {
    inventory
        .reset_verification(measure.id)
        .map_err(JobError::from_error)?;
    let result = verify(inventory, measure.id, bridge, source, progress);
    if result.is_err() {
        let _ = inventory.reset_verification(measure.id);
    }
    result
}

fn verify(
    inventory: &Inventory,
    measure: i64,
    bridge: &Bridge,
    source: &Selection,
    progress: &Progress,
) -> Result<u64> {
    let mut skipped = 0;
    let mut last = None;
    loop {
        check_cancelled(progress)?;
        let entries = inventory
            .duplicate_candidates_after(measure, last.as_ref())
            .map_err(JobError::from_error)?;
        for entry in &entries.rows {
            check_cancelled(progress)?;
            if let Some(digest) = file_digest(bridge, source, entry, progress)? {
                inventory
                    .record_digest(measure, &entry.document_id, &digest)
                    .map_err(JobError::from_error)?;
                let placement =
                    exact_representative(inventory, measure, bridge, source, entry, progress)?;
                let reference = match &placement {
                    Placement::Existing(id) => Some(id.as_str()),
                    Placement::New => Some(entry.document_id.as_str()),
                    Placement::Unavailable => None,
                };
                if let Some(reference) = reference {
                    inventory
                        .record_verified_group(measure, &entry.document_id, reference)
                        .map_err(JobError::from_error)?;
                } else {
                    skipped += 1;
                }
            } else {
                skipped += 1;
            }
            progress.processed.fetch_add(1, Relaxed);
        }
        if !entries.has_more {
            break;
        }
        last = entries.rows.last().cloned();
    }
    check_cancelled(progress)?;
    Ok(skipped)
}

enum Placement {
    Existing(String),
    New,
    Unavailable,
}

fn exact_representative(
    inventory: &Inventory,
    measure: i64,
    bridge: &Bridge,
    source: &Selection,
    entry: &Entry,
    progress: &Progress,
) -> Result<Placement> {
    let mut unavailable = false;
    for page in 0.. {
        check_cancelled(progress)?;
        let representatives = inventory
            .verification_candidates(measure, &entry.document_id, page)
            .map_err(JobError::from_error)?;
        for candidate in representatives.rows {
            match same_content(bridge, source, entry, &candidate, progress)? {
                Some(true) => return Ok(Placement::Existing(candidate.document_id)),
                Some(false) => {}
                None => unavailable = true,
            }
        }
        if !representatives.has_more {
            break;
        }
    }
    Ok(if unavailable {
        Placement::Unavailable
    } else {
        Placement::New
    })
}

fn unchanged(bridge: &Bridge, source: &Selection, entry: &Entry) -> bool {
    bridge
        .document(source, &entry.document_id)
        .is_ok_and(|document| {
            !document.is_directory
                && document.bytes == entry.bytes
                && entry
                    .modified_ms
                    .is_none_or(|stamp| document.modified_ms == Some(stamp))
        })
}

fn file_digest(
    bridge: &Bridge,
    source: &Selection,
    entry: &Entry,
    progress: &Progress,
) -> Result<Option<[u8; 32]>> {
    let Some(size) = entry.bytes else {
        return Ok(None);
    };
    if !unchanged(bridge, source, entry) {
        return Ok(None);
    }
    let Ok(mut file) = bridge.open_content(source, &entry.document_id) else {
        return Ok(None);
    };
    let mut remaining = size;
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 64 * 1024];
    while remaining > 0 {
        check_cancelled(progress)?;
        let count = remaining.min(buffer.len() as u64) as usize;
        if file.read_exact(&mut buffer[..count]).is_err() {
            return Ok(None);
        }
        hash.update(&buffer[..count]);
        remaining -= count as u64;
    }
    check_cancelled(progress)?;
    if !at_eof(&mut file) || !unchanged(bridge, source, entry) {
        return Ok(None);
    }
    Ok(Some(hash.finalize().into()))
}

fn same_content(
    bridge: &Bridge,
    source: &Selection,
    left: &Entry,
    right: &Entry,
    progress: &Progress,
) -> Result<Option<bool>> {
    check_cancelled(progress)?;
    let Some(size) = left.bytes else {
        return Ok(None);
    };
    if right.bytes != Some(size)
        || !unchanged(bridge, source, left)
        || !unchanged(bridge, source, right)
    {
        return Ok(None);
    }
    let (Ok(mut left_file), Ok(mut right_file)) = (
        bridge.open_content(source, &left.document_id),
        bridge.open_content(source, &right.document_id),
    ) else {
        return Ok(None);
    };
    let mut remaining = size;
    let mut left_buffer = vec![0; 64 * 1024];
    let mut right_buffer = vec![0; 64 * 1024];
    while remaining > 0 {
        check_cancelled(progress)?;
        let count = remaining.min(left_buffer.len() as u64) as usize;
        if left_file.read_exact(&mut left_buffer[..count]).is_err()
            || right_file.read_exact(&mut right_buffer[..count]).is_err()
        {
            return Ok(None);
        }
        if left_buffer[..count] != right_buffer[..count] {
            return Ok(
                (unchanged(bridge, source, left) && unchanged(bridge, source, right))
                    .then_some(false),
            );
        }
        remaining -= count as u64;
    }
    check_cancelled(progress)?;
    Ok((at_eof(&mut left_file)
        && at_eof(&mut right_file)
        && unchanged(bridge, source, left)
        && unchanged(bridge, source, right))
    .then_some(true))
}

fn at_eof(reader: &mut impl Read) -> bool {
    loop {
        match reader.read(&mut [0]) {
            Ok(count) => return count == 0,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(_) => return false,
        }
    }
}

fn check_cancelled(progress: &Progress) -> Result<()> {
    if progress.cancelled.load(Relaxed) {
        Err(JobError::Cancelled)
    } else {
        Ok(())
    }
}
