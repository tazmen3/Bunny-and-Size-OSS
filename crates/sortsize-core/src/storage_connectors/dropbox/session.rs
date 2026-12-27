//! One authorized account for the length of a scan.
//!
//! An access token lasts a few hours and Dropbox may ask a client to slow
//! down. Neither may discard a long inventory, so both are handled here.
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use super::{DropboxClient, DropboxOAuth, Transport};
use crate::{
    CancellationToken,
    storage_connectors::{Capabilities, Page, RemoteError, RemoteSource, TreePage},
};

/// Renew before the announced expiry, so that a request does not cross it.
const EXPIRY_MARGIN: u64 = 60;
/// Beyond this wait the user is told rather than kept waiting.
const LONGEST_WAIT: u64 = 300;
const RATE_LIMIT_WAITS: u32 = 5;
const OUTAGE_RETRIES: u32 = 3;
const CANCEL_POLL: Duration = Duration::from_millis(50);

pub struct DropboxSession {
    oauth: DropboxOAuth,
    client: DropboxClient,
    refresh_token: String,
    rotated: bool,
    expires: Instant,
    cancel: CancellationToken,
    pub(super) waiting: Arc<AtomicBool>,
    second: Duration,
}

impl DropboxSession {
    /// `waiting` is raised while the session pauses before asking again.
    pub fn open(
        oauth: DropboxOAuth,
        refresh_token: &str,
        cancel: CancellationToken,
        waiting: Arc<AtomicBool>,
    ) -> Result<Self, RemoteError> {
        Self::with_transport(oauth, refresh_token, cancel, waiting, Transport::new())
    }

    pub(super) fn with_transport(
        oauth: DropboxOAuth,
        refresh_token: &str,
        cancel: CancellationToken,
        waiting: Arc<AtomicBool>,
        transport: Transport,
    ) -> Result<Self, RemoteError> {
        let tokens = oauth.refresh(refresh_token)?;
        let client = DropboxClient::with_transport(tokens.access_token(), transport)?;
        let mut session = Self {
            oauth,
            client,
            refresh_token: refresh_token.to_owned(),
            rotated: false,
            expires: Instant::now(),
            cancel,
            waiting,
            second: Duration::from_secs(1),
        };
        session.accept(&tokens)?;
        Ok(session)
    }

    #[cfg(test)]
    pub(super) fn set_second(&mut self, second: Duration) {
        self.second = second;
    }

    /// The renewable credential, only when Dropbox replaced the one given to
    /// `open`. The caller stores it, even when the scan failed.
    pub fn rotated_refresh_token(&self) -> Option<&str> {
        self.rotated.then_some(self.refresh_token.as_str())
    }

    fn accept(&mut self, tokens: &super::DropboxTokens) -> Result<(), RemoteError> {
        self.client.authorize(tokens.access_token())?;
        if let Some(replacement) = tokens.refresh_token()
            && replacement != self.refresh_token
        {
            self.refresh_token = replacement.to_owned();
            self.rotated = true;
        }
        let usable = tokens.expires_in().saturating_sub(EXPIRY_MARGIN);
        let now = Instant::now();
        self.expires = now.checked_add(Duration::from_secs(usable)).unwrap_or(now);
        Ok(())
    }

    fn renew_when_due(&mut self) -> Result<(), RemoteError> {
        if Instant::now() >= self.expires {
            let tokens = self.oauth.refresh(&self.refresh_token)?;
            self.accept(&tokens)?;
        }
        Ok(())
    }

    /// Repeats one read as the policy above allows.
    fn read<T>(
        &mut self,
        mut request: impl FnMut(&mut DropboxClient) -> Result<T, RemoteError>,
    ) -> Result<T, RemoteError> {
        let (mut renewed, mut limited, mut outages) = (false, 0, 0);
        loop {
            if self.cancel.is_cancelled() {
                return Err(RemoteError::Cancelled);
            }
            let error = match self
                .renew_when_due()
                .and_then(|()| request(&mut self.client))
            {
                Ok(page) => return Ok(page),
                Err(error) => error,
            };
            let seconds = match error {
                // The token may have been cut short: ask once for another one.
                RemoteError::Authentication if !renewed => {
                    renewed = true;
                    self.expires = Instant::now();
                    continue;
                }
                RemoteError::RateLimited {
                    retry_after_seconds,
                } if limited < RATE_LIMIT_WAITS => {
                    limited += 1;
                    let seconds = retry_after_seconds.unwrap_or(1 << limited);
                    if seconds > LONGEST_WAIT {
                        return Err(error);
                    }
                    seconds
                }
                RemoteError::Unavailable if outages < OUTAGE_RETRIES => {
                    outages += 1;
                    1 << (outages - 1)
                }
                _ => return Err(error),
            };
            self.wait(seconds)?;
        }
    }

    fn wait(&self, seconds: u64) -> Result<(), RemoteError> {
        let end = Instant::now() + self.second * u32::try_from(seconds).unwrap_or(u32::MAX);
        self.waiting.store(true, Ordering::Relaxed);
        let result = loop {
            if self.cancel.is_cancelled() {
                break Err(RemoteError::Cancelled);
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break Ok(());
            }
            thread::sleep(left.min(CANCEL_POLL));
        };
        self.waiting.store(false, Ordering::Relaxed);
        result
    }
}

impl RemoteSource for DropboxSession {
    fn capabilities(&self) -> Capabilities {
        self.client.capabilities()
    }

    fn list(&mut self, folder: &str, cursor: Option<&str>) -> Result<Page, RemoteError> {
        self.read(|client| client.list(folder, cursor))
    }

    fn tree(&mut self, root: &str, cursor: Option<&str>) -> Option<Result<TreePage, RemoteError>> {
        self.read(|client| client.tree(root, cursor).transpose())
            .transpose()
    }
}
