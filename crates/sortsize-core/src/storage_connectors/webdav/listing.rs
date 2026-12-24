use super::{RemoteEntry, RemoteError, WebDavClient, status_error};
use crate::storage_connectors::RemoteKind;
use roxmltree::{Document, Node, ParsingOptions};
use std::borrow::Cow;

const DAV: &str = "DAV:";

pub(super) fn xml_text(bytes: &[u8]) -> Result<Cow<'_, str>, RemoteError> {
    // XML processors must accept both UTF-8 and BOM-marked UTF-16 (RFC 4918 §19).
    let little = bytes.starts_with(&[0xff, 0xfe]);
    if little || bytes.starts_with(&[0xfe, 0xff]) {
        let (chunks, remainder) = bytes[2..].as_chunks::<2>();
        if !remainder.is_empty() {
            return Err(RemoteError::InvalidResponse);
        }
        let words = chunks.iter().map(|&b| {
            if little {
                u16::from_le_bytes(b)
            } else {
                u16::from_be_bytes(b)
            }
        });
        return char::decode_utf16(words)
            .collect::<Result<String, _>>()
            .map(Cow::Owned)
            .map_err(|_| RemoteError::InvalidResponse);
    }
    std::str::from_utf8(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes))
        .map(Cow::Borrowed)
        .map_err(|_| RemoteError::InvalidResponse)
}

pub(super) fn parse(
    client: &WebDavClient,
    folder: &str,
    xml: &str,
) -> Result<Vec<RemoteEntry>, RemoteError> {
    let document = Document::parse_with_options(
        xml,
        ParsingOptions {
            nodes_limit: 160_000,
            ..Default::default()
        },
    )
    .map_err(|_| RemoteError::InvalidResponse)?;
    let multistatus = document.root_element();
    if !multistatus.has_tag_name((DAV, "multistatus")) {
        return Err(RemoteError::InvalidResponse);
    }
    let base = folder.trim_end_matches('/');
    let mut entries = Vec::new();
    let mut found_collection = false;
    for response in children(multistatus, "response") {
        let href = child(response, "href")
            .and_then(|n| n.text())
            .ok_or(RemoteError::InvalidResponse)?;
        let path = client.path(href)?;
        let status = child(response, "status").map(code).transpose()?;
        let (kind, name) = properties(response)?;
        let path_without_slash = path.trim_end_matches('/');
        if path_without_slash == base {
            if let Some(status) = status.filter(|s| *s != 200) {
                return Err(status_error(status));
            }
            if found_collection || kind != RemoteKind::Directory {
                return Err(RemoteError::InvalidResponse);
            }
            found_collection = true;
            continue;
        }
        let segment = path_without_slash
            .strip_prefix(base)
            .and_then(|p| p.strip_prefix('/'))
            .filter(|s| !s.is_empty() && !s.contains('/'))
            .ok_or(RemoteError::InvalidResponse)?;
        entries.push(RemoteEntry {
            name: name.unwrap_or(segment).to_owned(),
            id: path,
            kind: if status.is_none_or(|s| s == 200) {
                kind
            } else {
                RemoteKind::Unavailable
            },
        });
    }
    if !found_collection {
        return Err(RemoteError::InvalidResponse);
    }
    Ok(entries)
}

fn properties<'a>(response: Node<'a, '_>) -> Result<(RemoteKind, Option<&'a str>), RemoteError> {
    let mut resource = None;
    let mut name = None;
    let mut bytes = None;
    for propstat in children(response, "propstat") {
        let status = child(propstat, "status").ok_or(RemoteError::InvalidResponse)?;
        if code(status)? != 200 {
            continue;
        }
        let prop = child(propstat, "prop").ok_or(RemoteError::InvalidResponse)?;
        if let Some(ty) = child(prop, "resourcetype") {
            resource = Some(if child(ty, "redirectref").is_some() {
                RemoteKind::Unavailable
            } else if child(ty, "collection").is_some() {
                RemoteKind::Directory
            } else if ty.children().any(|n| n.is_element()) {
                RemoteKind::Unavailable
            } else {
                RemoteKind::File {
                    logical_bytes: None,
                }
            });
        }
        if let Some(value) = child(prop, "displayname")
            .and_then(|n| n.text())
            .filter(|n| !n.is_empty())
        {
            name = Some(value);
        }
        if let Some(value) = child(prop, "getcontentlength").and_then(|n| n.text()) {
            bytes = value.trim().parse::<u64>().ok();
        }
    }
    let kind = match resource {
        Some(RemoteKind::File { .. }) => RemoteKind::File {
            logical_bytes: bytes,
        },
        Some(other) => other,
        None => RemoteKind::Unavailable,
    };
    Ok((kind, name))
}

fn children<'a, 'i>(node: Node<'a, 'i>, name: &'static str) -> impl Iterator<Item = Node<'a, 'i>> {
    node.children().filter(move |n| n.has_tag_name((DAV, name)))
}

fn child<'a, 'i>(node: Node<'a, 'i>, name: &'static str) -> Option<Node<'a, 'i>> {
    children(node, name).next()
}

fn code(node: Node<'_, '_>) -> Result<u16, RemoteError> {
    let mut line = node
        .text()
        .ok_or(RemoteError::InvalidResponse)?
        .split_ascii_whitespace();
    if !line.next().is_some_and(|s| s.starts_with("HTTP/")) {
        return Err(RemoteError::InvalidResponse);
    }
    line.next()
        .and_then(|s| s.parse().ok())
        .filter(|v| (100..600).contains(v))
        .ok_or(RemoteError::InvalidResponse)
}
