//! Formatting of optional inventory values. Never reopen paths while displaying a page.
use crate::units::Units;
use sortsize_core::acquisition::WindowsFileProperties;

pub(crate) fn iso_size(
    regular: bool,
    logical: Option<u64>,
    directory_sum: Option<u64>,
    units: Units,
) -> String {
    let bytes = if regular {
        logical.and_then(sortsize_core::optical::iso_file_data_bytes)
    } else {
        directory_sum
    };
    bytes.map(|value| units.format(value)).unwrap_or_default()
}

pub(crate) fn average(
    logical: Option<u64>,
    files: Option<u64>,
    complete: bool,
    units: Units,
) -> String {
    let Some((bytes, count)) = logical.zip(files).filter(|(_, n)| complete && *n != 0) else {
        return String::new();
    };
    let rounded = (u128::from(bytes) + u128::from(count / 2)) / u128::from(count);
    units.format(rounded as u64)
}

pub(crate) fn attributes(properties: Option<WindowsFileProperties>) -> String {
    attribute_text(properties.map(|p| p.attributes))
}

pub(crate) fn attribute_text(bits: Option<u32>) -> String {
    let Some(bits) = bits else {
        return String::new();
    };
    // Keep the entire mask, including flags introduced after this version.
    let flags: String = [
        (1, 'R'),
        (2, 'H'),
        (4, 'S'),
        (16, 'D'),
        (32, 'A'),
        (128, 'N'),
        (256, 'T'),
        (512, 'P'),
        (1024, 'L'),
        (2048, 'C'),
        (4096, 'O'),
        (8192, 'I'),
        (16384, 'E'),
    ]
    .into_iter()
    .filter_map(|(bit, label)| (bits & bit != 0).then_some(label))
    .collect();
    if flags.is_empty() {
        format!("0x{bits:08X}")
    } else {
        format!("{flags}  0x{bits:08X}")
    }
}

pub(crate) fn compression(
    properties: Option<WindowsFileProperties>,
    logical: Option<u64>,
) -> String {
    // Check the persisted flags as well, including for imported snapshots.
    const COMPRESSED: u32 = 0x800;
    const SPARSE_OR_DIRECTORY: u32 = 0x200 | 0x10;
    let Some((compressed, bytes)) = properties
        .filter(|p| p.attributes & (COMPRESSED | SPARSE_OR_DIRECTORY) == COMPRESSED)
        .and_then(|p| p.compressed_bytes)
        .zip(logical)
        .filter(|(_, bytes)| *bytes != 0)
    else {
        return String::new();
    };
    // Cluster rounding can make the compressed stream occupy more than EOF.
    // Preserve a negative saving and do the rounding in integer arithmetic.
    let delta = i128::from(bytes) - i128::from(compressed);
    let tenths = (delta.unsigned_abs() * 1000 + u128::from(bytes / 2)) / u128::from(bytes);
    format!(
        "{}{} %",
        if delta < 0 && tenths != 0 { "−" } else { "" },
        crate::number_format::tenths(tenths)
    )
}

#[derive(Default)]
pub(crate) struct NativePathColumns {
    pub parent: String,
    pub length: String,
    pub depth: String,
}

/// Measurements apply only to absolute native inventory paths. Provider keys
/// and display labels cannot substitute for a native path.
pub(crate) fn native_path_columns(
    path: &std::path::Path,
    root: Option<&std::path::Path>,
) -> NativePathColumns {
    use std::path::Component;
    if !path.is_absolute() {
        return NativePathColumns::default();
    }
    let depth = root
        .and_then(|root| relative_path(path, root))
        .and_then(|relative| {
            relative.components().try_fold(0usize, |depth, component| {
                matches!(component, Component::Normal(_)).then_some(depth + 1)
            })
        });
    let parent = path
        .parent()
        .map(crate::tree::native_label)
        .unwrap_or_default();
    // Same native units as the path length search criterion (ADR 0096):
    // UTF-16 units without the extended-length prefix on Windows, bytes
    // elsewhere. Unpaired surrogates count; no trailing NUL.
    let length = sortsize_core::criteria::native_path_length(path);
    NativePathColumns {
        parent,
        length: crate::number_format::integer(u128::from(length)),
        depth: depth
            .map(|n| crate::number_format::integer(n as u128))
            .unwrap_or_default(),
    }
}

fn relative_path<'a>(
    path: &'a std::path::Path,
    root: &std::path::Path,
) -> Option<&'a std::path::Path> {
    if !root.is_absolute() {
        return None;
    }
    if let Ok(relative) = path.strip_prefix(root) {
        return Some(relative);
    }
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        let mut path = path.components();
        let mut root = root.components();
        let (Some(Component::Prefix(a)), Some(Component::Prefix(b))) = (path.next(), root.next())
        else {
            return None;
        };
        let equivalent = match (a.kind(), b.kind()) {
            (
                Prefix::Disk(a) | Prefix::VerbatimDisk(a),
                Prefix::Disk(b) | Prefix::VerbatimDisk(b),
            ) => a.eq_ignore_ascii_case(&b),
            (
                Prefix::UNC(a, s) | Prefix::VerbatimUNC(a, s),
                Prefix::UNC(b, t) | Prefix::VerbatimUNC(b, t),
            ) => a == b && s == t,
            _ => false,
        };
        if equivalent {
            return path.as_path().strip_prefix(root.as_path()).ok();
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn extended_metrics_preserve_unknowns_and_cluster_rounding() {
        let _scope = crate::presentation::Context {
            language: crate::locale::Language::English,
            ..Default::default()
        }
        .enter();
        assert_eq!(
            average(Some(18), Some(3), true, Units::Binary),
            Units::Binary.format(6)
        );
        assert!(average(Some(0), Some(0), true, Units::Binary).is_empty());
        assert!(average(Some(123), Some(2), false, Units::Binary).is_empty());
        let properties = |compressed_bytes| {
            Some(WindowsFileProperties {
                attributes: 0x820,
                compressed_bytes,
            })
        };
        assert_eq!(attributes(properties(None)), "AC  0x00000820");
        let sparse = Some(WindowsFileProperties {
            attributes: 0xA00,
            compressed_bytes: Some(0),
        });
        assert!(compression(sparse, Some(8192)).is_empty());
        assert!(compression(properties(None), Some(5000)).is_empty());
        assert!(compression(properties(Some(1)), Some(0)).is_empty());
        assert_eq!(compression(properties(Some(4096)), Some(8192)), "50.0 %");
        assert_eq!(compression(properties(Some(4096)), Some(2048)), "−100.0 %");
    }
    #[cfg(windows)]
    #[test]
    fn native_path_columns_count_utf16_without_verbatim_prefix_and_with_unpaired_surrogates() {
        use std::{
            ffi::OsString,
            os::windows::ffi::{OsStrExt, OsStringExt},
            path::Path,
        };
        let root = Path::new(r"\\server\share\folder");
        let path =
            Path::new(r"\\?\UNC\server\share\folder\🐇").join(OsString::from_wide(&[0xD800]));
        let values = native_path_columns(&path, Some(root));
        assert_eq!(values.parent, r"\\?\UNC\server\share\folder\🐇");
        assert_eq!(values.depth, "2");
        // The ordinary form \\server\... is counted, as the search criterion does.
        assert_eq!(
            values.length,
            (path.as_os_str().encode_wide().count() - 8 + 2).to_string()
        );
        assert_eq!(native_path_columns(root, Some(root)).depth, "0");
        assert!(
            native_path_columns(&path, Some(Path::new(r"\\other\share")))
                .depth
                .is_empty()
        );
        assert!(
            native_path_columns(Path::new("provider-key"), Some(root))
                .length
                .is_empty()
        );
    }
}
