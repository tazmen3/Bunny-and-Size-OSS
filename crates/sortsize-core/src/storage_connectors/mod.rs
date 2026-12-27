//! Read-only storage providers. Folder IDs and paging cursors are opaque.
use std::fmt;

#[cfg(any(target_os = "linux", windows))]
pub mod credentials;
#[cfg(any(target_os = "linux", windows))]
pub mod dropbox;
#[cfg(any(target_os = "linux", windows))]
pub mod dsm;
#[cfg(any(target_os = "linux", windows))]
pub mod webdav;
#[cfg(windows)]
pub mod wpd;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Capabilities {
    pub logical_sizes: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemoteKind {
    Directory,
    File { logical_bytes: Option<u64> },
    Unavailable,
}

#[derive(Debug, PartialEq, Eq)]
pub struct RemoteEntry {
    pub id: String,
    pub name: String,
    pub kind: RemoteKind,
}

pub struct Page {
    pub entries: Vec<RemoteEntry>,
    pub next: Option<String>,
}

/// One change to the picture of a whole tree. Later entries win.
#[derive(Debug, PartialEq, Eq)]
pub struct TreeEntry {
    /// Key below the root: `/` before each segment, equal for equal places.
    pub path: String,
    /// Nothing when this place, and all below it, went away meanwhile.
    pub item: Option<RemoteEntry>,
    /// The provider hides a part of this folder.
    pub unread: bool,
}

pub struct TreePage {
    pub entries: Vec<TreeEntry>,
    pub next: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemoteError {
    AccessDenied,
    NotFound,
    Authentication,
    RateLimited { retry_after_seconds: Option<u64> },
    Unavailable,
    InvalidResponse,
    Cancelled,
}

impl fmt::Display for RemoteError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(match self {
            Self::AccessDenied => "remote access denied",
            Self::NotFound => "remote folder not found",
            Self::Authentication => "remote authentication failed",
            Self::RateLimited { .. } => "remote request rate limited",
            Self::Unavailable => "remote source unavailable",
            Self::InvalidResponse => "invalid remote response",
            Self::Cancelled => "remote operation cancelled",
        })
    }
}

impl std::error::Error for RemoteError {}

pub trait RemoteSource {
    fn capabilities(&self) -> Capabilities;
    /// Lists the immediate children of an opaque folder locator.
    fn list(&mut self, folder: &str, cursor: Option<&str>) -> Result<Page, RemoteError>;
    /// Lists everything below a folder, in any order, when the provider can.
    /// `list` must work all the same: it takes over when this does not.
    fn tree(
        &mut self,
        _root: &str,
        _cursor: Option<&str>,
    ) -> Option<Result<TreePage, RemoteError>> {
        None
    }
}
