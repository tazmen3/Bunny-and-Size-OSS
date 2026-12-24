//! Optional current properties of an explicitly selected local inventory page.
//! Unavailable, excluded and unsupported values stay unknown.
use super::Guard;
use std::{path::Path, sync::atomic::AtomicBool};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LivePropertyRequest {
    pub permissions: bool,
    pub version: bool,
    pub author: bool,
    pub last_saved: bool,
    pub description: bool,
    pub ntfs_external: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LiveProperties {
    pub permissions: Option<String>,
    pub version: Option<String>,
    pub author: Option<String>,
    pub last_saved: Option<String>,
    pub description: Option<String>,
    pub ntfs_external: Option<u64>,
}

/// Call only from a worker with the current live scan's guard. Reads object
/// DACL entries, PE version information, embedded Office Open XML properties
/// and, on NTFS, the external data clusters of the unnamed file stream.
pub fn read_live_properties(
    guard: &Guard,
    path: &Path,
    request: LivePropertyRequest,
    cancelled: &AtomicBool,
) -> LiveProperties {
    #[cfg(windows)]
    {
        super::windows::live::read(guard, path, request, cancelled)
    }
    #[cfg(not(windows))]
    {
        let _ = (guard, path, request, cancelled);
        LiveProperties::default()
    }
}
