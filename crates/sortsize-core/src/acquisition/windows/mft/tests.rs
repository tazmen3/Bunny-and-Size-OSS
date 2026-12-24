use super::*;
struct DenyRead<'a>(&'a Path);
impl DenyRead<'_> {
    fn apply(path: &Path) -> DenyRead<'_> {
        assert!(
            std::process::Command::new("icacls")
                .arg(path)
                .args(["/deny", "*S-1-1-0:(RA,S)", "/Q"])
                .output()
                .unwrap()
                .status
                .success()
        );
        DenyRead(path)
    }
}
impl Drop for DenyRead<'_> {
    fn drop(&mut self) {
        let result = std::process::Command::new("icacls")
            .arg(self.0)
            .args(["/remove:d", "*S-1-1-0", "/Q"])
            .output();
        if !std::thread::panicking() {
            assert!(result.unwrap().status.success());
        }
    }
}
const REF: u64 = 0x0013_0000_0000_0035;
fn file_response() -> Vec<u8> {
    let mut b = vec![0u8; 144];
    let first = size_of::<QUERY_FILE_LAYOUT_OUTPUT>();
    let stream = first + size_of::<FILE_LAYOUT_ENTRY>();
    let word =
        |b: &mut [u8], at: usize, value: u32| b[at..at + 4].copy_from_slice(&value.to_le_bytes());
    word(&mut b, 0, 1);
    word(&mut b, 4, first as u32);
    word(&mut b, first, 1);
    b[first + 16..first + 24].copy_from_slice(&REF.to_le_bytes());
    word(
        &mut b,
        first + offset_of!(FILE_LAYOUT_ENTRY, FirstStreamOffset),
        (stream - first) as u32,
    );
    word(&mut b, stream, 2);
    b[stream + 16..stream + 24].copy_from_slice(&8192i64.to_le_bytes());
    b[stream + 24..stream + 32].copy_from_slice(&4200i64.to_le_bytes());
    word(
        &mut b,
        stream + offset_of!(STREAM_LAYOUT_ENTRY, AttributeTypeCode),
        0x80,
    );
    b
}

#[test]
fn exact_references_only_and_malformed_offsets_fail_closed() {
    let data = file_response();
    let rows = parse(&data, &[REF]).unwrap();
    assert_eq!((rows[0].length, rows[0].allocated), (4200, 8192));
    assert!(parse(&data, &[REF + 1]).is_none());
    let mut data = data;
    data[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(parse(&data, &[REF]).is_none());
    for end in 0..size_of::<QUERY_FILE_LAYOUT_OUTPUT>()
        + size_of::<FILE_LAYOUT_ENTRY>()
        + offset_of!(STREAM_LAYOUT_ENTRY, StreamIdentifier)
    {
        assert!(parse(&file_response()[..end], &[REF]).is_none());
    }
}

#[test]
fn named_data_resident_special_and_duplicate_records_use_handles() {
    let mut data = file_response();
    let file = size_of::<QUERY_FILE_LAYOUT_OUTPUT>();
    let stream = file + size_of::<FILE_LAYOUT_ENTRY>();
    let name = stream + offset_of!(STREAM_LAYOUT_ENTRY, StreamIdentifier);
    data[name..name + 2].copy_from_slice(&65u16.to_le_bytes());
    data[stream + 44..stream + 48].copy_from_slice(&2u32.to_le_bytes());
    assert!(parse(&data, &[REF]).unwrap().is_empty());
    data[stream + 44..stream + 48].fill(0);
    data[stream + 8..stream + 12].copy_from_slice(&STREAM_LAYOUT_ENTRY_RESIDENT.to_le_bytes());
    assert!(parse(&data, &[REF]).unwrap().is_empty());
    data[stream + 8..stream + 12].fill(0);
    data[file + 12..file + 16].copy_from_slice(&FILE_ATTRIBUTE_SPARSE_FILE.to_le_bytes());
    assert!(parse(&data, &[REF]).unwrap().is_empty());
    let mut dupe = data.clone();
    let next = dupe.len() - file;
    dupe[..4].copy_from_slice(&2u32.to_le_bytes());
    dupe[file + 4..file + 8].copy_from_slice(&(next as u32).to_le_bytes());
    dupe.extend_from_slice(&data[file..]);
    assert!(parse(&dupe, &[REF, REF + 1]).is_none());
}

#[test]
fn ntfs_scope_hardlinks_fallback_and_denied_children() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("scope");
    fs::create_dir(&root).unwrap();
    if !is_ntfs(&root) {
        return;
    }
    let file = root.join("one");
    let denied_file = root.join("denied");
    fs::write(&file, vec![7; 15_007]).unwrap();
    fs::hard_link(&file, root.join("two")).unwrap();
    fs::hard_link(&file, tmp.path().join("outside")).unwrap();
    fs::write(&denied_file, b"secret").unwrap();
    let _restore = DenyRead::apply(&denied_file);
    let guard = Guard::open(&root, Policy::default())
        .unwrap()
        .with_scan_observation(ScanObservation::NtfsMft);
    assert!(guard.scan_directory(tmp.path()).is_err());
    let result = (|| -> io::Result<_> {
        let mut list = guard.scan_directory(&root)?;
        let mut names = Vec::new();
        while let Some(row) = list.next().transpose()? {
            if row.path() == denied_file {
                assert_eq!(
                    list.observe(&guard, &row, true, false).unwrap_err().kind(),
                    io::ErrorKind::PermissionDenied
                );
            } else {
                let from_mft_scan = list.observe(&guard, &row, true, false)?;
                let strict = guard.observe_options(row.path(), true, false)?;
                assert_eq!(from_mft_scan, strict);
            }
            names.push(row.file_name().to_owned());
        }
        names.sort();
        Ok(names)
    })();
    assert_eq!(
        result.unwrap(),
        ["denied", "one", "two"].map(OsString::from)
    );
    eprintln!(
        "Authorized occurrences served from MFT: {}",
        guard.mft_observations()
    );
    if guard.mft_observations() == 0 {
        let Some(LocalFileId::Windows { volume_serial, .. }) = guard.root_stamp.identity else {
            panic!("missing NTFS ID")
        };
        for rights in [FILE_READ_ATTRIBUTES, GENERIC_READ] {
            let result =
                open_volume(&device_name(&guard).unwrap(), volume_serial, rights).map(drop);
            eprintln!("Verified NTFS volume handle, access mask {rights:#x}: {result:?}");
        }
    }
    // Dedicated hardware qualification can require the capability rather
    // than silently exercise fallback on an unprivileged Windows desktop.
    if std::env::var_os("BUNNY_TEST_REQUIRE_MFT").is_some() {
        assert_eq!(guard.mft_observations(), 2);
    }
}

#[test]
fn injected_layout_reads_only_authorized_ids_and_preserves_each_link_name() {
    use std::os::windows::fs::MetadataExt;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    if !is_ntfs(root) {
        return;
    }
    let one = root.join("one");
    let denied = root.join("denied");
    fs::write(&one, vec![7; 4200]).unwrap();
    fs::write(&denied, vec![5; 4200]).unwrap();
    fs::hard_link(&one, root.join("two")).unwrap();
    let guard = Guard::open(root, Policy::default()).unwrap();
    let Some(LocalFileId::Windows {
        file_id,
        volume_serial,
    }) = guard.inspect(&one).unwrap().identity
    else {
        panic!("missing NTFS ID")
    };
    let Some(LocalFileId::Windows {
        file_id: denied_id, ..
    }) = guard.inspect(&denied).unwrap().identity
    else {
        panic!("missing NTFS ID")
    };
    let attrs = fs::metadata(&one).unwrap().file_attributes();
    let _restore = DenyRead::apply(&denied);
    let list = open_directory(&guard, root).unwrap();
    let candidates = vec![
        ("denied".into(), denied_id, attrs),
        ("one".into(), file_id, attrs),
        ("two".into(), file_id, attrs),
        ("../elsewhere".into(), file_id, attrs),
        ("one".into(), denied_id, attrs),
    ];
    let remaining = std::cell::Cell::new(1);
    let cancelled = authorized_batch(
        &list,
        volume_serial,
        candidates.clone(),
        |_| {
            if remaining.replace(0) == 0 {
                Err(io::ErrorKind::Interrupted.into())
            } else {
                Ok(true)
            }
        },
        |_| panic!("cancelled batch reached the volume query"),
    );
    assert!(matches!(cancelled, Err(error) if error.kind() == io::ErrorKind::Interrupted));
    let records = authorized_batch(
        &list,
        volume_serial,
        candidates,
        |_| Ok(true),
        |ids| {
            let id = u64::from_le_bytes(file_id[..8].try_into().unwrap());
            assert_eq!(ids, &[id]);
            let mut response = file_response();
            let first = size_of::<QUERY_FILE_LAYOUT_OUTPUT>();
            response[first + 16..first + 24].copy_from_slice(&id.to_le_bytes());
            response[first + 12..first + 16].copy_from_slice(&attrs.to_le_bytes());
            Ok(parse(&response, ids).unwrap())
        },
    )
    .unwrap();
    assert_eq!(records.len(), 2);
    for (row, name) in records.iter().zip(["one", "two"]) {
        assert!(row.matches(OsStr::new(name), file_id));
        assert_eq!(row.stamp.length, 4200);
        assert_eq!(
            row.stamp.properties.allocated,
            MetadataValue::Known {
                value: 8192,
                accuracy: ValueAccuracy::Exact
            }
        );
    }
}

#[test]
fn read_ahead_aborts_before_query_when_protected_workspace_is_replaced() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    if !is_ntfs(root) {
        return;
    }
    let work = root.join("work");
    fs::create_dir(&work).unwrap();
    let guard = Guard::open(root, Policy::default())
        .unwrap()
        .with_internal_state(Guard::open(&work, Policy::default()).unwrap())
        .unwrap();
    let list = open_directory(&guard, root).unwrap();
    fs::rename(&work, root.join("old")).unwrap();
    fs::write(&work, b"replacement").unwrap();
    let Some(LocalFileId::Windows {
        file_id,
        volume_serial,
    }) = guard.inspect(&work).unwrap().identity
    else {
        panic!("missing NTFS ID")
    };
    let candidates = vec![("work".into(), file_id, FILE_ATTRIBUTE_NORMAL)];
    let result = authorized_batch(
        &list,
        volume_serial,
        candidates,
        |name| Ok(!guard.skip_internal_entry(&root.join(name))?),
        |_| panic!("unverified workspace reached the volume query"),
    );
    assert!(matches!(result,Err(error) if error.kind()==io::ErrorKind::PermissionDenied));
}

#[test]
fn ordinary_fallback_rejects_replaced_occurrence_even_when_parent_time_matches() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    if !is_ntfs(root) {
        return;
    }
    let path = root.join("one");
    fs::write(&path, b"original").unwrap();
    let guard = Guard::open(root, Policy::default())
        .unwrap()
        .with_scan_observation(ScanObservation::NtfsMft);
    let mut list = guard.scan_directory(root).unwrap();
    let row = list.next().unwrap().unwrap();
    let before = guard.inspect(root).unwrap();
    fs::rename(&path, root.join("still-pinned")).unwrap();
    fs::write(&path, b"replaced").unwrap();
    metadata_open(root, FILE_WRITE_ATTRIBUTES)
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(before.modified.unwrap()))
        .unwrap();
    list.validate(&guard.inspect(root).unwrap()).unwrap();
    assert!(list.observe(&guard, &row, true, true).is_err());
    assert_eq!(list.ntfs_stats().stale_rows, 1);
}
