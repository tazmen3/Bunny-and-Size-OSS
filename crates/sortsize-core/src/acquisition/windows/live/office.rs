//! Read only the OPC package relationships and their embedded core-properties
//! part. Never instantiate Office, invoke a registered handler, extract files,
//! resolve external relationships, or examine the document body.
use super::{LiveProperties, LivePropertyRequest, display_text};
use roxmltree::{Document, ParsingOptions};
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    sync::atomic::{AtomicBool, Ordering},
};
use zip::{
    ZipReadOptions,
    read::{ArchiveOffset, Config},
    unstable::read::ZipIterable,
};

const MAX_XML: u64 = 64 * 1024;
const REL: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const CORE_REL: &str =
    "http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties";
const CORE: &str = "http://schemas.openxmlformats.org/package/2006/metadata/core-properties";
const DC: &str = "http://purl.org/dc/elements/1.1/";
const TERMS: &str = "http://purl.org/dc/terms/";

struct Budget<'a> {
    file: File,
    remaining: usize,
    cancelled: &'a AtomicBool,
}

impl Read for Budget<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.remaining == 0 || self.cancelled.load(Ordering::Relaxed) {
            // Interrupted would be retried by read_exact.
            return Err(io::ErrorKind::Other.into());
        }
        let len = buf.len().min(self.remaining);
        let count = self.file.read(&mut buf[..len])?;
        self.remaining -= count;
        Ok(count)
    }
}
impl Seek for Budget<'_> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.file.seek(pos)
    }
}

fn xml_part(archive: &mut ZipIterable<Budget<'_>>, name: &str) -> Option<String> {
    let files = archive.files().ok()?;
    let mut found = None;
    while let Some(entry) = files.next() {
        let entry = entry.ok()?;
        if entry.name_raw() != name.as_bytes() {
            continue;
        }
        if found.is_some()
            || entry.encrypted()
            || entry.compressed_size() > MAX_XML
            || entry.size() > MAX_XML
        {
            return None;
        }
        let declared = entry.size();
        let part = entry
            .with_reader(files.reader_mut(), ZipReadOptions::default())
            .ok()?;
        let mut bytes = Vec::new();
        part.take(MAX_XML + 1).read_to_end(&mut bytes).ok()?;
        if bytes.len() as u64 != declared {
            return None;
        }
        found = Some(xml_text(bytes)?);
    }
    found
}

fn xml_text(bytes: Vec<u8>) -> Option<String> {
    if bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) {
        let (words, tail) = bytes[2..].as_chunks::<2>();
        if !tail.is_empty() {
            return None;
        }
        let convert = if bytes[0] == 0xFF {
            u16::from_le_bytes
        } else {
            u16::from_be_bytes
        };
        return String::from_utf16(&words.iter().copied().map(convert).collect::<Vec<_>>()).ok();
    }
    String::from_utf8(bytes).ok()
}

fn document(xml: &str) -> Option<Document<'_>> {
    Document::parse_with_options(
        xml.trim_start_matches('\u{feff}'),
        ParsingOptions {
            allow_dtd: false,
            nodes_limit: 2048,
            ..Default::default()
        },
    )
    .ok()
}

fn core_part(rels: &str) -> Option<String> {
    let doc = document(rels)?;
    let root = doc.root_element();
    if !root.has_tag_name((REL, "Relationships")) {
        return None;
    }
    let mut matches = root
        .children()
        .filter(|n| n.has_tag_name((REL, "Relationship")) && n.attribute("Type") == Some(CORE_REL));
    let rel = matches.next()?;
    if matches.next().is_some() || rel.attribute("TargetMode").is_some_and(|s| s != "Internal") {
        return None;
    }
    let target = rel.attribute("Target")?;
    let path = target.strip_prefix('/').unwrap_or(target);
    if path.len() > 1024
        || path.contains(['\\', ':', '#', '?'])
        || path.split('/').any(|p| matches!(p, "" | "." | ".."))
    {
        return None;
    }
    Some(path.to_owned())
}

fn properties(file: File, cancelled: &AtomicBool) -> Option<String> {
    let reader = Budget {
        file,
        remaining: 2 * 1024 * 1024,
        cancelled,
    };
    let mut archive = ZipIterable::try_new(
        reader,
        Config {
            archive_offset: ArchiveOffset::Known(0),
        },
    )
    .ok()?;
    if archive.len() > 1024 {
        return None;
    }
    let rels = xml_part(&mut archive, "_rels/.rels")?;
    let part = core_part(&rels)?;
    xml_part(&mut archive, &part)
}

pub(super) fn collect(
    file: File,
    request: LivePropertyRequest,
    result: &mut LiveProperties,
    cancelled: &AtomicBool,
) {
    let Some(xml) = properties(file, cancelled) else {
        return;
    };
    let Some(doc) = document(&xml) else { return };
    let root = doc.root_element();
    if !root.has_tag_name((CORE, "coreProperties")) {
        return;
    }
    let value = |ns, key| {
        root.children()
            .find(|n| n.has_tag_name((ns, key)))
            .and_then(|n| n.text())
            .and_then(display_text)
    };
    if request.author {
        result.author = value(DC, "creator");
    }
    if request.description {
        result.description = value(DC, "title").or_else(|| value(DC, "description"));
    }
    if request.last_saved {
        result.last_saved = value(TERMS, "modified");
    }
}
