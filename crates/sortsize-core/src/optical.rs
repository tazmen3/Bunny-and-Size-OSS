//! Estimated ISO file data with one independent extent per regular-file occurrence.
//! Directory records, descriptors, path tables and session overhead are excluded.

const LOGICAL_BLOCK: u64 = 2048;

/// Bytes added after a file's payload to reach the next 2048-byte boundary.
pub fn iso_file_padding(logical: u64) -> u64 {
    (LOGICAL_BLOCK - logical % LOGICAL_BLOCK) % LOGICAL_BLOCK
}

/// Returns None when the independently padded byte count does not fit in u64.
pub fn iso_file_data_bytes(logical: u64) -> Option<u64> {
    logical.checked_add(iso_file_padding(logical))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_data_per_file_boundaries_and_overflow() {
        for (size, padded) in [(0, 0), (1, 2048), (2047, 2048), (2048, 2048), (2049, 4096)] {
            assert_eq!(iso_file_data_bytes(size), Some(padded));
        }
        let last = u64::MAX - 2047;
        assert_eq!(iso_file_data_bytes(last), Some(last));
        assert_eq!(iso_file_data_bytes(last + 1), None);
        assert_eq!(iso_file_data_bytes(u64::MAX), None);
    }
}
