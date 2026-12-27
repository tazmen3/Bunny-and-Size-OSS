//! Dropbox API v2, limited to OAuth and read-only file metadata.

mod oauth;
mod session;
#[cfg(test)]
mod tests;

use std::{io::Read, time::Duration};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use ureq::http::{Response, StatusCode, header};
use ureq::{Agent, Body};

use super::{
    Capabilities, Page, RemoteEntry, RemoteError, RemoteKind, RemoteSource, TreeEntry, TreePage,
};

pub use oauth::{DropboxAuthorization, DropboxOAuth, DropboxTokens};
pub use session::DropboxSession;

const API_ORIGIN: &str = "https://api.dropboxapi.com";
const LIST_FOLDER: &str = "/2/files/list_folder";
const CONTINUE_LIST: &str = "/2/files/list_folder/continue";
const REVOKE: &str = "/2/auth/token/revoke";
const PAGE_LIMIT: u32 = 500;
const TREE_PAGE_LIMIT: u32 = 2000;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
/// Dropbox prepares a page of a whole tree for longer than one folder.
const TREE_TIMEOUT: Duration = Duration::from_secs(30);
const PAGE_BODY_BYTES: u64 = 8 * 1024 * 1024;
const ERROR_BODY_BYTES: u64 = 64 * 1024;

/// Dropbox represents the account root by an empty locator.
pub const ROOT_FOLDER: &str = "";

/// The locator of a typed folder. Dropbox wants a leading slash, no trailing
/// one, and an empty path for the whole account.
pub fn folder_path(typed: &str) -> String {
    let inner = typed.trim().trim_matches('/');
    if inner.is_empty() {
        ROOT_FOLDER.to_owned()
    } else {
        format!("/{inner}")
    }
}

/// A client for one authorized Dropbox account, one attempt per request.
/// [`DropboxSession`] adds renewal and waits for a whole scan.
pub struct DropboxClient {
    transport: Transport,
    authorization: String,
}

impl DropboxClient {
    pub fn new(access_token: &str) -> Result<Self, RemoteError> {
        Self::with_transport(access_token, Transport::new())
    }

    fn with_transport(access_token: &str, transport: Transport) -> Result<Self, RemoteError> {
        let mut client = Self {
            transport,
            authorization: String::new(),
        };
        client.authorize(access_token)?;
        Ok(client)
    }

    fn authorize(&mut self, access_token: &str) -> Result<(), RemoteError> {
        if !valid_secret(access_token) {
            return Err(RemoteError::Authentication);
        }
        self.authorization = format!("Bearer {access_token}");
        Ok(())
    }

    /// Revoke this OAuth grant with Dropbox, including its associated refresh token.
    pub fn revoke(&self) -> Result<(), RemoteError> {
        let response = self
            .transport
            .agent
            .post(self.transport.endpoint(REVOKE))
            .header(header::AUTHORIZATION, self.authorization.as_str())
            .header(header::CONTENT_TYPE, "application/json")
            .send("null")
            .map_err(transport_error)?;
        check_status(response)?;
        Ok(())
    }

    /// One page of a listing. `next` is empty on the last one.
    fn list_request<T: DeserializeOwned>(
        &self,
        folder: &str,
        cursor: Option<&str>,
        recursive: bool,
    ) -> Result<(Vec<T>, Option<String>), RemoteError> {
        let (limit, timeout) = if recursive {
            (TREE_PAGE_LIMIT, TREE_TIMEOUT)
        } else {
            (PAGE_LIMIT, REQUEST_TIMEOUT)
        };
        let result: ListResult<T> = match cursor {
            Some("") => return Err(RemoteError::InvalidResponse),
            Some(cursor) => self.post(CONTINUE_LIST, ContinueList { cursor }, timeout)?,
            None => self.post(
                LIST_FOLDER,
                StartList {
                    path: folder,
                    recursive,
                    include_deleted: false,
                    include_non_downloadable_files: true,
                    limit,
                },
                timeout,
            )?,
        };
        if result.has_more && result.cursor.is_empty() {
            return Err(RemoteError::InvalidResponse);
        }
        Ok((result.entries, result.has_more.then_some(result.cursor)))
    }

    fn post<T: DeserializeOwned>(
        &self,
        endpoint: &str,
        body: impl Serialize,
        timeout: Duration,
    ) -> Result<T, RemoteError> {
        let body = serde_json::to_vec(&body).map_err(|_| RemoteError::InvalidResponse)?;
        let response = self
            .transport
            .agent
            .post(self.transport.endpoint(endpoint))
            .config()
            .timeout_global(Some(timeout))
            .build()
            .header(header::AUTHORIZATION, self.authorization.as_str())
            .header(header::CONTENT_TYPE, "application/json")
            .send(body.as_slice())
            .map_err(transport_error)?;
        read_json(check_status(response)?, PAGE_BODY_BYTES)
    }
}

impl RemoteSource for DropboxClient {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            logical_sizes: true,
        }
    }

    fn list(&mut self, folder: &str, cursor: Option<&str>) -> Result<Page, RemoteError> {
        let (entries, next) = self.list_request::<ListEntry>(folder, cursor, false)?;
        let entries = entries
            .into_iter()
            .map(ListEntry::into_remote_entry)
            .collect::<Result<_, _>>()?;
        Ok(Page { entries, next })
    }

    fn tree(&mut self, root: &str, cursor: Option<&str>) -> Option<Result<TreePage, RemoteError>> {
        let page = self.list_request::<PlacedEntry>(root, cursor, true);
        Some(page.and_then(|(entries, next)| {
            let root = root.to_lowercase();
            let entries = entries
                .into_iter()
                .filter_map(|entry| entry.into_tree_entry(&root).transpose())
                .collect::<Result<_, _>>()?;
            Ok(TreePage { entries, next })
        }))
    }
}

#[derive(Serialize)]
struct StartList<'a> {
    path: &'a str,
    recursive: bool,
    include_deleted: bool,
    include_non_downloadable_files: bool,
    limit: u32,
}

#[derive(Serialize)]
struct ContinueList<'a> {
    cursor: &'a str,
}

#[derive(Deserialize)]
struct ListResult<T> {
    entries: Vec<T>,
    cursor: String,
    has_more: bool,
}

#[derive(Deserialize)]
struct ListEntry {
    id: String,
    name: String,
    #[serde(rename = ".tag")]
    tag: String,
    size: Option<u64>,
}

impl ListEntry {
    fn into_remote_entry(self) -> Result<RemoteEntry, RemoteError> {
        if self.id.is_empty() || self.name.is_empty() {
            return Err(RemoteError::InvalidResponse);
        }

        let kind = match self.tag.as_str() {
            "folder" => RemoteKind::Directory,
            "file" => RemoteKind::File {
                logical_bytes: self.size,
            },
            _ => RemoteKind::Unavailable,
        };
        Ok(RemoteEntry {
            id: self.id,
            name: self.name,
            kind,
        })
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct SharingInfo {
    no_access: bool,
    traverse_only: bool,
}

/// An entry of a recursive listing. A deleted one has no identifier.
#[derive(Deserialize)]
struct PlacedEntry {
    #[serde(rename = ".tag")]
    tag: String,
    #[serde(default)]
    id: String,
    name: String,
    size: Option<u64>,
    path_lower: Option<String>,
    sharing_info: Option<SharingInfo>,
}

impl PlacedEntry {
    /// Nothing for the root, which Dropbox lists among its own content.
    fn into_tree_entry(self, root: &str) -> Result<Option<TreeEntry>, RemoteError> {
        let path = self
            .path_lower
            .as_deref()
            .and_then(|path| path.strip_prefix(root))
            .ok_or(RemoteError::InvalidResponse)?
            .to_owned();
        if path.is_empty() && self.tag == "folder" {
            return Ok(None);
        }
        if !path.starts_with('/') {
            return Err(RemoteError::InvalidResponse);
        }
        let unread = self.tag == "folder"
            && self
                .sharing_info
                .is_some_and(|info| info.no_access || info.traverse_only);
        let item = if self.tag == "deleted" {
            None
        } else {
            let entry = ListEntry {
                id: self.id,
                name: self.name,
                tag: self.tag,
                size: self.size,
            };
            Some(entry.into_remote_entry()?)
        };
        Ok(Some(TreeEntry { path, item, unread }))
    }
}

struct Transport {
    agent: Agent,
    origin: String,
}

impl Transport {
    fn new() -> Self {
        Self::with_origin(API_ORIGIN.to_owned(), true)
    }

    fn with_origin(origin: String, https_only: bool) -> Self {
        let config = Agent::config_builder()
            .https_only(https_only)
            .max_redirects(0)
            .max_redirects_will_error(false)
            .max_response_header_size(32 * 1024)
            .http_status_as_error(false)
            .timeout_connect(Some(Duration::from_secs(5)))
            .timeout_global(Some(REQUEST_TIMEOUT));
        #[cfg(test)]
        let config = if https_only {
            config
        } else {
            config.proxy(None)
        };
        Self {
            agent: config.build().into(),
            origin,
        }
    }

    fn endpoint(&self, path: &str) -> String {
        format!("{}{path}", self.origin)
    }
}

fn read_json<T: DeserializeOwned>(
    mut response: Response<Body>,
    max_bytes: u64,
) -> Result<T, RemoteError> {
    if response
        .body()
        .content_length()
        .is_some_and(|size| size > max_bytes)
    {
        return Err(RemoteError::InvalidResponse);
    }
    let mut bytes = Vec::new();
    response
        .body_mut()
        .as_reader()
        .take(max_bytes + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| transport_error(error.into()))?;
    if bytes.len() as u64 > max_bytes {
        return Err(RemoteError::InvalidResponse);
    }
    serde_json::from_slice(&bytes).map_err(|_| RemoteError::InvalidResponse)
}

fn check_status(response: Response<Body>) -> Result<Response<Body>, RemoteError> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    Err(match status {
        StatusCode::UNAUTHORIZED => authentication_error(response),
        StatusCode::FORBIDDEN => RemoteError::AccessDenied,
        StatusCode::NOT_FOUND => RemoteError::NotFound,
        StatusCode::CONFLICT => lookup_error(response),
        StatusCode::TOO_MANY_REQUESTS => rate_limit_error(response),
        StatusCode::REQUEST_TIMEOUT => RemoteError::Unavailable,
        _ if status.is_server_error() => RemoteError::Unavailable,
        _ => RemoteError::InvalidResponse,
    })
}

#[derive(Deserialize)]
struct ApiError {
    error: LookupError,
}

#[derive(Deserialize)]
struct LookupError {
    #[serde(rename = ".tag")]
    tag: String,
    path: Option<Tag>,
}

#[derive(Deserialize)]
struct Tag {
    #[serde(rename = ".tag")]
    tag: String,
}

fn authentication_error(response: Response<Body>) -> RemoteError {
    match read_json::<ApiError>(response, ERROR_BODY_BYTES) {
        Ok(error)
            if matches!(
                error.error.tag.as_str(),
                "missing_scope" | "route_access_denied"
            ) =>
        {
            RemoteError::AccessDenied
        }
        _ => RemoteError::Authentication,
    }
}

#[derive(Deserialize)]
struct RateLimitResponse {
    error: RateLimitDetails,
}

#[derive(Deserialize)]
struct RateLimitDetails {
    retry_after: Option<u64>,
}

fn rate_limit_error(response: Response<Body>) -> RemoteError {
    let retry_after_seconds = response
        .headers()
        .get(header::RETRY_AFTER)
        .and_then(|header| header.to_str().ok())
        .and_then(|seconds| seconds.parse().ok())
        .or_else(|| {
            read_json::<RateLimitResponse>(response, ERROR_BODY_BYTES)
                .ok()
                .and_then(|result| result.error.retry_after)
        });
    RemoteError::RateLimited {
        retry_after_seconds,
    }
}

fn lookup_error(response: Response<Body>) -> RemoteError {
    match read_json::<ApiError>(response, ERROR_BODY_BYTES) {
        Ok(error) if error.error.tag == "path" => {
            match error.error.path.as_ref().map(|path| path.tag.as_str()) {
                Some("not_found" | "not_folder") => RemoteError::NotFound,
                Some("restricted_content" | "access_denied") => RemoteError::AccessDenied,
                _ => RemoteError::InvalidResponse,
            }
        }
        Ok(error) if error.error.tag == "reset" => RemoteError::Unavailable,
        Ok(_) => RemoteError::InvalidResponse,
        Err(error) => error,
    }
}

fn transport_error(error: ureq::Error) -> RemoteError {
    match error {
        ureq::Error::BodyExceedsLimit(_)
        | ureq::Error::LargeResponseHeader(..)
        | ureq::Error::Http(_)
        | ureq::Error::Protocol(_)
        | ureq::Error::RequireHttpsOnly(_) => RemoteError::InvalidResponse,
        _ => RemoteError::Unavailable,
    }
}

fn valid_secret(secret: &str) -> bool {
    !secret.is_empty() && secret.len() <= 8192 && secret.bytes().all(|byte| byte.is_ascii_graphic())
}
