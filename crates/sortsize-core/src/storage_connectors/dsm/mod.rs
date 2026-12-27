//! Read-only inventory of a Synology NAS through DSM and File Station.
//! Only API discovery, login, folder listings and logout are ever requested.
#[cfg(test)]
mod tests;
mod tls;

pub use tls::Fingerprint;

use super::{
    Capabilities, Page, RemoteEntry, RemoteError, RemoteKind, RemoteSource,
    credentials::StoredSecret,
};
use serde::{Deserialize, de::DeserializeOwned};
use std::{
    io::Read,
    sync::{Arc, Mutex},
    time::Duration,
};
use ureq::{Agent, http::Uri};

const BODY_LIMIT: u64 = 16 * 1024 * 1024;
const PAGE_SIZE: u64 = 1000;
const MAX_DEPTH: usize = 128;
const DEFAULT_PORT: u16 = 5001;
const AUTH: &str = "SYNO.API.Auth";
const LIST: &str = "SYNO.FileStation.List";
const DEVICE_NAME: &str = "Bunny and Size";
/// Folder locator covering every shared folder visible to the account.
pub const ALL_SHARES: &str = "/";
/// DSM shows the personal folder of the account twice: alone, and inside the
/// folder of every account when that one is visible.
const OWN_HOME: &str = "/home";
const ALL_HOMES: &str = "/homes";

/// HTTPS origin of DSM. `nas` and `192.0.2.4` select the DSM port 5001.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint(String);

impl Endpoint {
    pub fn parse(text: &str) -> Result<Self, ConnectError> {
        Self::with_scheme(text, "https")
    }

    fn with_scheme(text: &str, scheme: &str) -> Result<Self, ConnectError> {
        let text = text.trim();
        let explicit = text.contains("://");
        let full = if explicit {
            text.to_owned()
        } else {
            format!("{scheme}://{text}")
        };
        if full.len() > 512 || !full.is_ascii() || full.contains(['@', '?', '#', '\\']) {
            return Err(ConnectError::Address);
        }
        let uri: Uri = full.parse().map_err(|_| ConnectError::Address)?;
        if uri.scheme_str() != Some(scheme) {
            return Err(ConnectError::HttpsRequired);
        }
        let host = uri.host().filter(|host| !host.is_empty());
        let (Some(host), Some(authority)) = (host, uri.authority()) else {
            return Err(ConnectError::Address);
        };
        if !matches!(uri.path(), "" | "/")
            || (authority.as_str() != host && authority.port_u16().is_none())
        {
            return Err(ConnectError::Address);
        }
        let host = host.to_ascii_lowercase();
        Ok(Self(match authority.port_u16() {
            Some(port) => format!("{scheme}://{host}:{port}"),
            None if explicit => format!("{scheme}://{host}"),
            None => format!("{scheme}://{host}:{DEFAULT_PORT}"),
        }))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Validates a shared folder or one of its folders. Empty selects every share.
pub fn folder_path(text: &str) -> Result<String, ConnectError> {
    let path = text.trim().trim_matches('/');
    if path.is_empty() {
        return Ok(ALL_SHARES.to_owned());
    }
    if path.split('/').all(valid_name) {
        Ok(format!("/{path}"))
    } else {
        Err(ConnectError::Address)
    }
}

pub struct Login<'a> {
    pub user: &'a str,
    pub password: &'a str,
    /// One-time code. Never stored.
    pub code: Option<&'a str>,
    /// Token of a previously approved device, replacing the one-time code.
    pub device: Option<&'a str>,
    /// Ask DSM for a device token. Only useful together with `code`.
    pub remember_device: bool,
    /// Certificate explicitly confirmed by the user.
    pub certificate: Option<Fingerprint>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectError {
    Address,
    HttpsRequired,
    /// Nothing was sent: this certificate needs an explicit confirmation.
    /// `changed` means that a different certificate had been confirmed.
    Certificate {
        fingerprint: Fingerprint,
        changed: bool,
    },
    Credentials,
    AccountDisabled,
    PermissionDenied,
    CodeRequired,
    CodeRejected,
    /// DSM enforces two-factor sign-in, not configured yet for this account.
    CodeSetupRequired,
    AddressBlocked,
    PasswordExpired,
    /// DSM or File Station does not expose the required API version.
    Unsupported,
    Source(RemoteError),
}

impl From<RemoteError> for ConnectError {
    fn from(error: RemoteError) -> Self {
        Self::Source(error)
    }
}

#[derive(Deserialize)]
struct Envelope<T> {
    success: bool,
    data: Option<T>,
    error: Option<Code>,
}

#[derive(Deserialize)]
struct Code {
    code: i64,
}

/// A transport failure, or a numeric DSM error whose meaning depends on the API.
enum Failure {
    Remote(RemoteError),
    Code(i64),
}

impl From<RemoteError> for Failure {
    fn from(error: RemoteError) -> Self {
        Self::Remote(error)
    }
}

#[derive(Deserialize)]
struct ApiInfo {
    path: String,
    #[serde(rename = "minVersion")]
    min: u32,
    #[serde(rename = "maxVersion")]
    max: u32,
}

#[derive(Deserialize)]
struct Apis {
    #[serde(rename = "SYNO.API.Auth")]
    auth: Option<ApiInfo>,
    #[serde(rename = "SYNO.FileStation.List")]
    list: Option<ApiInfo>,
}

#[derive(Deserialize)]
struct Session {
    sid: String,
    #[serde(alias = "device_id")]
    did: Option<String>,
}

#[derive(Deserialize)]
struct Listing {
    total: u64,
    offset: u64,
    #[serde(alias = "shares")]
    files: Vec<Item>,
}

#[derive(Deserialize)]
struct Item {
    isdir: bool,
    name: String,
    path: String,
    additional: Option<Additional>,
}

#[derive(Deserialize)]
struct Additional {
    size: Option<u64>,
}

/// One DSM session. Dropping it signs out.
pub struct DsmClient {
    agent: Agent,
    endpoint: Endpoint,
    auth_path: String,
    list_path: String,
    user: String,
    sid: StoredSecret,
    device: Option<StoredSecret>,
}

impl DsmClient {
    /// Checks the certificate and the APIs first, then sends the credentials
    /// once. A refused sign-in is never retried: DSM may block the address.
    pub fn connect(endpoint: &Endpoint, login: &Login<'_>) -> Result<Self, ConnectError> {
        let refused = Arc::new(Mutex::new(None));
        let agent = tls::agent(login.certificate, refused.clone())
            .ok_or(ConnectError::Source(RemoteError::Unavailable))?;
        Self::open(agent, endpoint, login).map_err(|error| {
            match refused.lock().ok().and_then(|mut seen| seen.take()) {
                Some(fingerprint) => ConnectError::Certificate {
                    fingerprint,
                    changed: login.certificate.is_some(),
                },
                None => error,
            }
        })
    }

    fn open(agent: Agent, endpoint: &Endpoint, login: &Login<'_>) -> Result<Self, ConnectError> {
        if login.user.is_empty()
            || login.password.is_empty()
            || login.user.len() + login.password.len() > 4096
        {
            return Err(ConnectError::Credentials);
        }
        let apis: Apis = get(
            &agent,
            endpoint,
            "query.cgi",
            &[
                ("api", "SYNO.API.Info"),
                ("version", "1"),
                ("method", "query"),
                ("query", &format!("{AUTH},{LIST}")),
            ],
            None,
        )
        .map_err(|error| match error {
            Failure::Remote(error) => ConnectError::Source(error),
            Failure::Code(_) => ConnectError::Unsupported,
        })?;
        let auth_path = supported(apis.auth, 6)?;
        let list_path = supported(apis.list, 2)?;

        let mut form = vec![
            ("api", AUTH),
            ("version", "6"),
            ("method", "login"),
            ("account", login.user),
            ("passwd", login.password),
            ("session", "FileStation"),
            ("format", "sid"),
        ];
        if let Some(code) = login.code {
            form.push(("otp_code", code));
            if login.remember_device {
                form.push(("enable_device_token", "yes"));
                form.push(("device_name", DEVICE_NAME));
            }
        } else if let Some(device) = login.device {
            form.push(("device_name", DEVICE_NAME));
            form.push(("device_id", device));
        }
        let response = agent
            .post(address(endpoint, &auth_path))
            .send_form(form)
            .map_err(|_| RemoteError::Unavailable)?;
        let session: Session = read(response).map_err(|error| match error {
            Failure::Remote(error) => ConnectError::Source(error),
            Failure::Code(code) => login_error(code),
        })?;
        // The identifier is sent back in a cookie: refuse anything that could
        // add an attribute or a header.
        if session.sid.is_empty()
            || !session
                .sid
                .bytes()
                .all(|b| b.is_ascii_graphic() && !matches!(b, b';' | b',' | b'"' | b'\\'))
        {
            return Err(RemoteError::InvalidResponse.into());
        }
        let secret = |value: &str| {
            StoredSecret::new(value).map_err(|_| ConnectError::Source(RemoteError::InvalidResponse))
        };
        Ok(Self {
            sid: secret(&session.sid)?,
            device: session
                .did
                .filter(|did| login.remember_device && !did.is_empty())
                .map(|did| secret(&did))
                .transpose()?,
            agent,
            endpoint: endpoint.clone(),
            auth_path,
            list_path,
            user: login.user.to_owned(),
        })
    }

    /// Token replacing the next one-time codes, when DSM issued one.
    pub fn device(&self) -> Option<&StoredSecret> {
        self.device.as_ref()
    }

    fn listing(&self, folder: &str, offset: u64) -> Result<Listing, RemoteError> {
        let offset = offset.to_string();
        let limit = PAGE_SIZE.to_string();
        // DSM expects JSON values here, so a path is a quoted JSON string.
        let path = serde_json::Value::from(folder).to_string();
        let mut query = vec![
            ("api", LIST),
            ("version", "2"),
            ("offset", offset.as_str()),
            ("limit", limit.as_str()),
            ("sort_by", "name"),
            ("sort_direction", "asc"),
        ];
        if folder == ALL_SHARES {
            query.push(("method", "list_share"));
        } else {
            query.push(("method", "list"));
            query.push(("folder_path", &path));
            query.push(("additional", r#"["size"]"#));
        }
        get(
            &self.agent,
            &self.endpoint,
            &self.list_path,
            &query,
            Some(self.sid.expose()),
        )
        .map_err(|error| match error {
            Failure::Remote(error) => error,
            Failure::Code(code) => list_error(code),
        })
    }

    /// Whether the personal folder can really be read under `/homes`. When in
    /// doubt it is kept: a file counted twice is better than a missing one.
    fn home_is_in_homes(&self) -> Result<bool, RemoteError> {
        let Some(homes) = readable(self.listing(ALL_HOMES, 0))? else {
            return Ok(false);
        };
        // DSM accepts any letter case at sign-in.
        let Some(own) = homes.files.iter().find(|item| {
            item.isdir
                && item.name.to_lowercase() == self.user.to_lowercase()
                && item.path == format!("{ALL_HOMES}/{}", item.name)
        }) else {
            return Ok(false);
        };
        Ok(readable(self.listing(&own.path, 0))?.is_some())
    }
}

/// Separates an unreadable folder from a failure of the whole connection.
fn readable(listing: Result<Listing, RemoteError>) -> Result<Option<Listing>, RemoteError> {
    match listing {
        Ok(listing) => Ok(Some(listing)),
        Err(RemoteError::AccessDenied | RemoteError::NotFound | RemoteError::InvalidResponse) => {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

impl Drop for DsmClient {
    fn drop(&mut self) {
        let query = [
            ("api", AUTH),
            ("version", "6"),
            ("method", "logout"),
            ("session", "FileStation"),
        ];
        // Best effort. DSM also expires an idle session by itself.
        let _ = self
            .agent
            .get(address(&self.endpoint, &self.auth_path))
            .query_pairs(query)
            .header("Cookie", format!("id={}", self.sid.expose()))
            .config()
            .timeout_global(Some(Duration::from_secs(5)))
            .build()
            .call();
    }
}

impl RemoteSource for DsmClient {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            logical_sizes: true,
        }
    }

    fn list(&mut self, folder: &str, cursor: Option<&str>) -> Result<Page, RemoteError> {
        let depth = folder.split('/').filter(|part| !part.is_empty()).count();
        if !folder.starts_with('/')
            || (folder != ALL_SHARES && !folder[1..].split('/').all(valid_name))
            || depth > MAX_DEPTH
        {
            return Err(RemoteError::InvalidResponse);
        }
        let offset = cursor
            .map_or(Ok(0), str::parse)
            .map_err(|_| RemoteError::InvalidResponse)?;
        let mut listing = self.listing(folder, offset)?;
        let received = listing.files.len() as u64;
        let end = offset + received;
        // An empty page before the announced end is a truncated listing.
        if listing.offset != offset
            || received > PAGE_SIZE
            || (received == 0 && end < listing.total)
        {
            return Err(RemoteError::InvalidResponse);
        }
        let shown = |path: &str| listing.files.iter().any(|item| item.path == path);
        if folder == ALL_SHARES && shown(OWN_HOME) && shown(ALL_HOMES) && self.home_is_in_homes()? {
            listing.files.retain(|item| item.path != OWN_HOME);
        }
        Ok(Page {
            entries: listing
                .files
                .into_iter()
                .map(|item| entry(folder, item))
                .collect(),
            next: (end < listing.total).then(|| end.to_string()),
        })
    }
}

fn entry(folder: &str, item: Item) -> RemoteEntry {
    let direct = item
        .path
        .strip_prefix(folder.trim_end_matches('/'))
        .and_then(|rest| rest.strip_prefix('/'))
        .is_some_and(valid_name);
    let kind = if !direct {
        // Never follow an answer outside of the requested folder.
        RemoteKind::Unavailable
    } else if item.isdir {
        RemoteKind::Directory
    } else {
        RemoteKind::File {
            logical_bytes: item.additional.and_then(|more| more.size),
        }
    };
    RemoteEntry {
        id: item.path,
        name: item.name,
        kind,
    }
}

fn valid_name(name: &str) -> bool {
    !matches!(name, "" | "." | "..") && !name.contains(['/', '\0'])
}

fn supported(api: Option<ApiInfo>, version: u32) -> Result<String, ConnectError> {
    let api = api.ok_or(ConnectError::Unsupported)?;
    let safe = !api.path.is_empty()
        && !api.path.starts_with('/')
        && !api.path.contains("..")
        && api
            .path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'/'));
    if !safe || !(api.min..=api.max).contains(&version) {
        return Err(ConnectError::Unsupported);
    }
    Ok(api.path)
}

fn address(endpoint: &Endpoint, path: &str) -> String {
    format!("{}/webapi/{path}", endpoint.as_str())
}

fn get<T: DeserializeOwned>(
    agent: &Agent,
    endpoint: &Endpoint,
    path: &str,
    query: &[(&str, &str)],
    sid: Option<&str>,
) -> Result<T, Failure> {
    let mut request = agent
        .get(address(endpoint, path))
        .query_pairs(query.iter().copied());
    if let Some(sid) = sid {
        request = request.header("Cookie", format!("id={sid}"));
    }
    read(request.call().map_err(|_| RemoteError::Unavailable)?)
}

fn read<T: DeserializeOwned>(mut response: ureq::http::Response<ureq::Body>) -> Result<T, Failure> {
    match response.status().as_u16() {
        200 => {}
        429 => {
            return Err(RemoteError::RateLimited {
                retry_after_seconds: None,
            }
            .into());
        }
        408 | 500..=599 => return Err(RemoteError::Unavailable.into()),
        _ => return Err(RemoteError::InvalidResponse.into()),
    }
    let mut bytes = Vec::new();
    response
        .body_mut()
        .as_reader()
        .take(BODY_LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| RemoteError::Unavailable)?;
    if bytes.len() as u64 > BODY_LIMIT {
        return Err(RemoteError::InvalidResponse.into());
    }
    // Failed calls may carry a differently shaped `data`: read the status first.
    let status: Envelope<serde::de::IgnoredAny> =
        serde_json::from_slice(&bytes).map_err(|_| RemoteError::InvalidResponse)?;
    if !status.success {
        return Err(match status.error {
            Some(error) => Failure::Code(error.code),
            None => RemoteError::InvalidResponse.into(),
        });
    }
    serde_json::from_slice::<Envelope<T>>(&bytes)
        .ok()
        .and_then(|envelope| envelope.data)
        .ok_or(Failure::Remote(RemoteError::InvalidResponse))
}

/// Codes of `SYNO.API.Auth`.
fn login_error(code: i64) -> ConnectError {
    match code {
        400 => ConnectError::Credentials,
        401 => ConnectError::AccountDisabled,
        105 | 402 => ConnectError::PermissionDenied,
        403 => ConnectError::CodeRequired,
        404 => ConnectError::CodeRejected,
        406 => ConnectError::CodeSetupRequired,
        407 => ConnectError::AddressBlocked,
        408..=410 => ConnectError::PasswordExpired,
        102..=104 => ConnectError::Unsupported,
        _ => ConnectError::Source(RemoteError::InvalidResponse),
    }
}

/// Codes of `SYNO.FileStation.List`, where 407 and 408 have another meaning.
fn list_error(code: i64) -> RemoteError {
    match code {
        106 | 107 | 119 => RemoteError::Authentication,
        105 | 407 => RemoteError::AccessDenied,
        408 => RemoteError::NotFound,
        402 => RemoteError::Unavailable,
        _ => RemoteError::InvalidResponse,
    }
}
