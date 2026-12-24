//! Synology uses the explicitly selected SMB share and the system session.
//! Converting a bookmark never contacts the NAS.

use super::smb;
use std::fmt;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InvalidAddress;

impl fmt::Display for InvalidAddress {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("expected a Synology SMB address identifying a share")
    }
}

impl std::error::Error for InvalidAddress {}

/// Convert an explicit SMB URL to the platform's native SMB address.
/// A Synology URL with the same host and share is also accepted. Names may
/// contain literal Unicode or URI-escaped UTF-8 bytes.
pub fn parse_address(input: &str) -> Result<smb::Target, InvalidAddress> {
    if input.len() > 32767 || input.contains(['@', '?', '#', '\\']) {
        return Err(InvalidAddress);
    }
    let address = input
        .strip_prefix("smb://")
        .or_else(|| input.strip_prefix("synology://"))
        .ok_or(InvalidAddress)?;
    let (host, path) = address.split_once('/').ok_or(InvalidAddress)?;
    if host.len() > 255
        || !host
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        || !host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_'))
    {
        return Err(InvalidAddress);
    }
    let path = path.strip_suffix('/').unwrap_or(path);
    #[cfg(windows)]
    let mut native = format!(r"\\{}", host.to_ascii_lowercase());
    for (index, encoded) in path.split('/').enumerate() {
        let part = decode_name(encoded)?;
        if part.is_empty()
            || part.len() > 4096
            || part.ends_with(['.', ' '])
            || part.chars().any(|ch| {
                ch.is_control()
                    || matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
            })
            || (index == 0 && part.eq_ignore_ascii_case("IPC$"))
        {
            return Err(InvalidAddress);
        }
        #[cfg(windows)]
        {
            native.push('\\');
            native.push_str(&part);
        }
    }
    #[cfg(target_os = "linux")]
    let native = format!("smb://{host}/{path}");
    smb::parse_target(&native).map_err(|_| InvalidAddress)
}

fn decode_name(encoded: &str) -> Result<String, InvalidAddress> {
    let mut result = Vec::with_capacity(encoded.len());
    let mut bytes = encoded.bytes();
    while let Some(byte) = bytes.next() {
        let decoded = if byte == b'%' {
            let hex = |byte: u8| (byte as char).to_digit(16).map(|digit| digit as u8);
            let upper = bytes.next().and_then(hex).ok_or(InvalidAddress)?;
            let lower = bytes.next().and_then(hex).ok_or(InvalidAddress)?;
            upper * 16 + lower
        } else {
            byte
        };
        result.push(decoded);
    }
    String::from_utf8(result).map_err(|_| InvalidAddress)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equivalent_urls_create_the_same_native_target() {
        let raw = parse_address("smb://NAS/Bureau/Été 2026").unwrap();
        let escaped = parse_address("synology://nas/Bureau/%C3%89t%C3%A9%202026/").unwrap();
        assert_eq!(raw, escaped);
        #[cfg(target_os = "linux")]
        assert_eq!(
            raw.share.unwrap().to_str(),
            Some("smb://nas/Bureau/%C3%89t%C3%A9%202026")
        );
        #[cfg(windows)]
        assert_eq!(raw.share.unwrap().to_str(), Some(r"\\nas\Bureau\Été 2026"));
    }

    #[test]
    fn rejects_hosts_without_shares_and_paths_that_change_the_scope() {
        for invalid in [
            "smb://host",
            "smb://host/",
            "smb://host//share",
            "smb://host:445/share",
            "smb://host/share/%2e%2e",
            "smb://host/share/..%20",
            "smb://host/share/%5Celsewhere",
            "smb://host/share/%2Felsewhere",
            "smb://host/share/%00",
            "smb://host/share/%FF",
            "smb://host/share/%",
            "smb://name:secret@host/share",
            "smb://host/share#fragment",
            "smb://host/share?option",
            "smb://host/IPC%24",
            "https://host/share",
        ] {
            assert_eq!(parse_address(invalid), Err(InvalidAddress), "{invalid}");
        }
    }
}
