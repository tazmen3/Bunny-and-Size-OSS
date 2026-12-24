//! RFC 4918 collection inventory. Only PROPFIND, Depth 1, on the selected origin.
mod listing;
#[cfg(test)]
mod tests;

use super::{Capabilities, Page, RemoteEntry, RemoteError, RemoteSource};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use std::{io::Read, time::Duration};
use ureq::{
    Agent,
    http::{HeaderValue, Request, Uri, header},
};

const BODY_LIMIT: u64 = 8 * 1024 * 1024;
const PAGE_SIZE: usize = 512;
/// Bound for a single explicitly imported CA certificate, including the PEM envelope.
pub const AUTHORITY_MAX_BYTES: usize = 64 * 1024;
const PROPERTIES: &str = r#"<propfind xmlns="DAV:"><prop><displayname/><resourcetype/><getcontentlength/></prop></propfind>"#;

pub struct WebDavClient {
    agent: Agent,
    endpoint: Uri,
    authorization: Option<HeaderValue>,
    pending: Option<Pending>,
}

struct Pending {
    folder: String,
    entries: std::vec::IntoIter<RemoteEntry>,
    page: u32,
}

impl WebDavClient {
    /// Builds a session without any I/O. Empty credentials select anonymous access.
    pub fn new(endpoint: &str, username: &str, password: &str) -> Result<Self, RemoteError> {
        Self::build(endpoint, username, password, true)
    }

    /// Trust only the selected certificate for this HTTPS origin and client lifetime.
    /// Hostname, expiry and chain validation remain enabled.
    pub fn with_authority(
        endpoint: &str,
        username: &str,
        password: &str,
        der_or_pem: &[u8],
    ) -> Result<Self, RemoteError> {
        use ureq::tls::{Certificate, RootCerts, TlsConfig};
        let mut client = Self::new(endpoint, username, password)?;
        if der_or_pem.is_empty() || der_or_pem.len() > AUTHORITY_MAX_BYTES {
            return Err(RemoteError::InvalidResponse);
        }
        let text = der_or_pem
            .strip_prefix(b"\xef\xbb\xbf")
            .unwrap_or(der_or_pem)
            .trim_ascii();
        let der = if let Some(body) = text.strip_prefix(b"-----BEGIN CERTIFICATE-----") {
            let body = body
                .strip_suffix(b"-----END CERTIFICATE-----")
                .ok_or(RemoteError::InvalidResponse)?;
            // Only one public certificate. Reject chains, keys and additional PEM blocks.
            let base64: Vec<_> = body
                .iter()
                .copied()
                .filter(|b| !b.is_ascii_whitespace())
                .collect();
            std::borrow::Cow::Owned(
                STANDARD
                    .decode(&base64)
                    .map_err(|_| RemoteError::InvalidResponse)?,
            )
        } else {
            std::borrow::Cow::Borrowed(der_or_pem)
        };
        webpki::anchor_from_trusted_cert(&der.as_ref().into())
            .map_err(|_| RemoteError::InvalidResponse)?;
        let certificate = Certificate::from_der(&der).to_owned();
        let tls = TlsConfig::builder()
            .root_certs(RootCerts::new_with_certs(&[certificate]))
            .build();
        client.agent = transport(true, tls);
        Ok(client)
    }

    fn build(endpoint: &str, user: &str, password: &str, https: bool) -> Result<Self, RemoteError> {
        let endpoint = parse_uri(endpoint)?;
        if endpoint.scheme_str() != Some(if https { "https" } else { "http" })
            || endpoint.authority().is_none()
        {
            return Err(RemoteError::InvalidResponse);
        }
        let authorization = if user.is_empty() && password.is_empty() {
            None
        } else {
            if user.is_empty()
                || user.contains(':')
                || user.len() + password.len() > 8192
                || user.chars().chain(password.chars()).any(char::is_control)
            {
                return Err(RemoteError::Authentication);
            }
            let encoded = STANDARD.encode(format!("{user}:{password}"));
            let mut value = HeaderValue::from_str(&format!("Basic {encoded}"))
                .map_err(|_| RemoteError::Authentication)?;
            value.set_sensitive(true);
            Some(value)
        };
        Ok(Self {
            agent: transport(https, ureq::tls::TlsConfig::default()),
            endpoint,
            authorization,
            pending: None,
        })
    }

    /// Exact escaped path, including any trailing slash selected by the user.
    pub fn root(&self) -> &str {
        self.endpoint.path()
    }

    fn children(&self, folder: &str) -> Result<Vec<RemoteEntry>, RemoteError> {
        let path = self.path(folder)?;
        let base = self.root().trim_end_matches('/');
        if path != folder
            || !(path == self.root() || path.strip_prefix(base).is_some_and(|p| p.starts_with('/')))
        {
            return Err(RemoteError::InvalidResponse);
        }
        // DAV bindings can form cycles across distinct hrefs. Bound traversal even
        // when a server exposes neither resource IDs nor a 208 Already Reported.
        if path[base.len()..]
            .split('/')
            .filter(|s| !s.is_empty())
            .count()
            > 128
        {
            return Err(RemoteError::InvalidResponse);
        }
        let uri = Uri::builder()
            .scheme(self.endpoint.scheme().unwrap().clone())
            .authority(self.endpoint.authority().unwrap().clone())
            .path_and_query(path)
            .build()
            .map_err(|_| RemoteError::InvalidResponse)?;
        let mut request = Request::builder()
            .method("PROPFIND")
            .uri(uri)
            .header("Depth", "1")
            .header("Apply-To-Redirect-Ref", "T")
            .header(header::CONTENT_TYPE, "application/xml; charset=utf-8");
        if let Some(auth) = &self.authorization {
            request = request.header(header::AUTHORIZATION, auth.clone());
        }
        let request = request
            .body(PROPERTIES)
            .map_err(|_| RemoteError::InvalidResponse)?;
        let mut response = self
            .agent
            .run(request)
            .map_err(|_| RemoteError::Unavailable)?;
        if response.status().as_u16() != 207 {
            return Err(status_error(response.status().as_u16()));
        }
        let mut bytes = Vec::new();
        response
            .body_mut()
            .as_reader()
            .take(BODY_LIMIT + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| RemoteError::Unavailable)?;
        if bytes.len() as u64 > BODY_LIMIT {
            return Err(RemoteError::InvalidResponse);
        }
        listing::parse(self, folder, &listing::xml_text(&bytes)?)
    }

    fn path(&self, href: &str) -> Result<String, RemoteError> {
        let uri = parse_uri(href)?;
        if uri.authority().is_some() {
            let default_port = if self.endpoint.scheme_str() == Some("https") {
                443
            } else {
                80
            };
            if uri.scheme() != self.endpoint.scheme()
                || !uri
                    .host()
                    .unwrap()
                    .eq_ignore_ascii_case(self.endpoint.host().unwrap())
                || uri.port_u16().unwrap_or(default_port)
                    != self.endpoint.port_u16().unwrap_or(default_port)
            {
                return Err(RemoteError::InvalidResponse);
            }
        } else if uri.scheme().is_some() || !href.starts_with('/') {
            return Err(RemoteError::InvalidResponse);
        }
        Ok(uri.path().to_owned())
    }
}

impl RemoteSource for WebDavClient {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            logical_sizes: true,
        }
    }

    fn list(&mut self, folder: &str, cursor: Option<&str>) -> Result<Page, RemoteError> {
        let mut pending = match (cursor, self.pending.take()) {
            (None, _) => Pending {
                folder: folder.to_owned(),
                entries: self.children(folder)?.into_iter(),
                page: 0,
            },
            (Some(cursor), Some(p)) if p.folder == folder && p.page.to_string() == cursor => p,
            _ => return Err(RemoteError::InvalidResponse),
        };
        let entries = pending.entries.by_ref().take(PAGE_SIZE).collect();
        let next = if pending.entries.len() > 0 {
            pending.page += 1;
            let next = pending.page.to_string();
            self.pending = Some(pending);
            Some(next)
        } else {
            None
        };
        Ok(Page { entries, next })
    }
}

fn transport(https: bool, tls: ureq::tls::TlsConfig) -> Agent {
    Agent::config_builder()
        .https_only(https)
        .tls_config(tls)
        .proxy(None)
        .allow_non_standard_methods(true)
        .http_status_as_error(false)
        .max_redirects(0)
        .max_redirects_will_error(false)
        .max_response_header_size(32 * 1024)
        .timeout_connect(Some(Duration::from_secs(5)))
        .timeout_global(Some(Duration::from_secs(20)))
        .build()
        .into()
}

fn status_error(code: u16) -> RemoteError {
    match code {
        401 => RemoteError::Authentication,
        403 => RemoteError::AccessDenied,
        404 | 410 => RemoteError::NotFound,
        429 => RemoteError::RateLimited {
            retry_after_seconds: None,
        },
        408 | 500..=599 => RemoteError::Unavailable,
        _ => RemoteError::InvalidResponse,
    }
}

fn parse_uri(value: &str) -> Result<Uri, RemoteError> {
    // Credentials belong in the explicit fields, never in URLs or query tokens.
    if value.len() > 32768 || !value.is_ascii() || value.contains(['?', '#', '\\']) {
        return Err(RemoteError::InvalidResponse);
    }
    let uri: Uri = value.parse().map_err(|_| RemoteError::InvalidResponse)?;
    if let Some(a) = uri.authority()
        && (a.as_str().contains('@')
            || a.host().is_empty()
            || (a.as_str() != a.host() && a.port().is_none()))
    {
        return Err(RemoteError::InvalidResponse);
    }
    let path = uri.path();
    if !path.starts_with('/')
        || path.contains("//")
        || path.split('/').any(|part| !safe_segment(part))
    {
        return Err(RemoteError::InvalidResponse);
    }
    Ok(uri)
}

/// Inspect escapes for unsafe path components without using decoded bytes as
/// identities or rebuilding an href from its display name.
fn safe_segment(segment: &str) -> bool {
    if !segment.contains('%') {
        return !matches!(segment, "." | "..")
            && !segment.bytes().any(|b| b.is_ascii_control() || b == b'\\');
    }
    let mut bytes = segment.as_bytes().to_vec();
    for pass in 0..4 {
        if bytes.iter().any(|b| b.is_ascii_control() || *b == b'\\')
            || bytes.split(|&b| b == b'/').any(|s| s == b"." || s == b"..")
        {
            return false;
        }
        let mut decoded = Vec::with_capacity(bytes.len());
        let mut chars = bytes.iter().copied().peekable();
        let mut changed = false;
        while let Some(b) = chars.next() {
            if b == b'%' {
                let mut peek = chars.clone();
                let byte = peek
                    .next()
                    .and_then(|b| char::from(b).to_digit(16))
                    .zip(peek.next().and_then(|b| char::from(b).to_digit(16)));
                if let Some((high, low)) = byte {
                    decoded.push((high * 16 + low) as u8);
                    chars = peek;
                    changed = true;
                    continue;
                }
                if pass == 0 {
                    return false;
                }
            }
            decoded.push(b);
        }
        if !changed {
            return true;
        }
        bytes = decoded;
    }
    false
}
