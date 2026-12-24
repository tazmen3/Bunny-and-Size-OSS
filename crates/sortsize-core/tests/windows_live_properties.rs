#![cfg(windows)]

use sortsize_core::acquisition::{Guard, Policy};
use sortsize_core::live_properties::{LiveProperties, LivePropertyRequest, read_live_properties};
use std::ffi::OsStr;
use std::fs;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_OFFLINE, FILE_STANDARD_INFO, FileStandardInfo,
    GetFileInformationByHandleEx, SetFileAttributesW,
};

const ALL: LivePropertyRequest = LivePropertyRequest {
    permissions: true,
    version: true,
    author: true,
    last_saved: true,
    description: true,
    ntfs_external: true,
};

fn guard(root: &Path) -> Guard {
    Guard::open(root, Policy::default()).unwrap()
}

fn read(root: &Path, path: &Path, fields: LivePropertyRequest) -> LiveProperties {
    read_live_properties(&guard(root), path, fields, &AtomicBool::new(false))
}

fn system32(relative: &str) -> PathBuf {
    PathBuf::from(std::env::var_os("SystemRoot").unwrap())
        .join("System32")
        .join(relative)
}

fn run(command: &mut Command) {
    let output = command.output().expect("start local fixture tool");
    assert!(
        output.status.success(),
        "{command:?}: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn powershell() -> Command {
    let mut command = Command::new(system32(r"WindowsPowerShell\v1.0\powershell.exe"));
    command.args(["-NoProfile", "-NonInteractive"]);
    command
}

#[test]
fn genuine_ooxml_and_pe_have_distinct_properties() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    run(powershell()
        .env("TEMP", root)
        .env("TMP", root)
        .arg("-File")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/live_properties.ps1"))
        .arg(root));
    let docx = root.join("sample.docx");
    let exe = root.join("sample.exe");

    // This explicit ACE precedes inherited ACEs and does not depend on the user's language.
    run(Command::new(system32("icacls.exe"))
        .arg(&docx)
        .args(["/deny", "*S-1-5-32-546:(WD)"]));
    let office = read(root, &docx, ALL);
    let pe = read(root, &exe, ALL);
    eprintln!(
        "DOCX author={:?} saved={:?} description={:?}; PE version={:?} description={:?}",
        office.author, office.last_saved, office.description, pe.version, pe.description
    );
    let acl = office.permissions.as_deref().expect("DACL for sample.docx");
    assert!(acl.contains("−S-1-5-32-546 0x00000002"), "{acl}");
    assert_eq!(office.author.as_deref(), Some("Bunny & Claude"));
    assert_eq!(office.description.as_deref(), Some("Titre & contrat"));
    assert_eq!(
        read(root, &root.join("untitled.docx"), ALL)
            .description
            .as_deref(),
        Some("Document & essai")
    );
    assert_eq!(office.last_saved.as_deref(), Some("2022-05-06T07:08:09Z"));
    assert_eq!(office.version, None);

    assert_eq!(pe.version.as_deref(), Some("7.8.9.10"));
    assert_eq!(pe.description.as_deref(), Some("Bunny synthetic PE"));
    assert_eq!(pe.last_saved, None);
    assert_eq!(pe.author, None);

    let large_docx = root.join("oversized.docx");
    assert!(fs::metadata(&large_docx).unwrap().len() < 64 * 1024);
    let limited = read(root, &large_docx, ALL);
    assert_eq!(limited.author, None);
    assert_eq!(limited.last_saved, None);
    assert_eq!(limited.description, None);
    assert!(limited.permissions.is_some());

    let large_pe = root.join("padded.exe");
    fs::copy(&exe, &large_pe).unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open(&large_pe)
        .unwrap()
        .set_len(64 * 1024 * 1024 + 1)
        .unwrap();
    let limited = read(root, &large_pe, ALL);
    assert_eq!(limited.version, None);
    assert_eq!(limited.description, None);
    assert!(limited.permissions.is_some());

    assert_eq!(
        read(
            root,
            &docx,
            LivePropertyRequest {
                author: true,
                ..Default::default()
            }
        ),
        LiveProperties {
            author: office.author,
            ..Default::default()
        }
    );
    assert_eq!(
        read(root, &exe, LivePropertyRequest::default()),
        LiveProperties::default()
    );

    // Reading the DACL and reading file contents are independent NTFS rights.
    for path in [&docx, &exe] {
        let expected = standard_allocation(path);
        assert!(expected > 0);
        run(Command::new(system32("icacls.exe"))
            .arg(path)
            .args(["/deny", "*S-1-1-0:(RD)"]));
        assert_eq!(
            fs::read(path).unwrap_err().kind(),
            std::io::ErrorKind::PermissionDenied
        );
        let denied = read(root, path, ALL);
        assert_eq!(denied.author, None);
        assert_eq!(denied.description, None);
        assert_eq!(denied.last_saved, None);
        assert_eq!(denied.version, None);
        assert!(denied.permissions.is_some());
        assert_eq!(denied.ntfs_external, Some(expected));
        assert_eq!(
            read(
                root,
                path,
                LivePropertyRequest {
                    ntfs_external: true,
                    ..Default::default()
                }
            )
            .ntfs_external,
            Some(expected)
        );
    }
}

#[test]
fn local_scope_rejects_junction_escape_and_parent_traversal() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("chosen");
    let outside = temp.path().join("neighbour");
    fs::create_dir(&root).unwrap();
    fs::create_dir(&outside).unwrap();
    let document = outside.join("visible.txt");
    fs::write(&document, "other scope").unwrap();
    fs::write(root.join("visible.txt"), "default stream").unwrap();
    let stream = root.join("visible.txt:private");
    fs::write(&stream, "alternate stream").unwrap();
    let junction = root.join("shortcut");
    run(powershell()
        .env("BUNNY_TEST_LINK", &junction)
        .env("BUNNY_TEST_TARGET", &outside)
        .args(["-Command", "$ErrorActionPreference='Stop'; New-Item -ItemType Junction -Path $env:BUNNY_TEST_LINK -Target $env:BUNNY_TEST_TARGET | Out-Null"]));
    assert!(read(&outside, &document, ALL).permissions.is_some());
    for path in [
        document,
        stream,
        junction.join("visible.txt"),
        junction.clone(),
        root.join("..").join("neighbour").join("visible.txt"),
    ] {
        assert_eq!(
            read(&root, &path, ALL),
            LiveProperties::default(),
            "{path:?}"
        );
    }
    assert!(Guard::open(&junction, Policy::default()).is_err());
}

#[test]
fn session_guard_rejects_replaced_root_and_internal_state() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("chosen");
    let private = root.join("internal");
    fs::create_dir_all(&private).unwrap();
    let guard = guard(&root).with_internal_state(guard(&private)).unwrap();
    let cancelled = AtomicBool::new(false);
    fs::write(private.join("state.txt"), "state").unwrap();
    for path in [private.join("state.txt"), root.join("INTERNAL/state.txt")] {
        assert_eq!(
            read_live_properties(&guard, &path, ALL, &cancelled),
            LiveProperties::default()
        );
    }
    let guard = Guard::open(&root, Policy::default()).unwrap();
    let name = root.join("source.txt");
    fs::write(&name, "old").unwrap();
    assert!(
        read_live_properties(&guard, &name, ALL, &cancelled)
            .permissions
            .is_some()
    );
    fs::rename(&root, temp.path().join("first")).unwrap();
    fs::create_dir(&root).unwrap();
    fs::write(&name, "replacement").unwrap();
    assert_eq!(
        read_live_properties(&guard, &name, ALL, &cancelled),
        LiveProperties::default()
    );
}

fn attributes(path: &OsStr, value: u32) {
    let wide: Vec<u16> = path.encode_wide().chain([0]).collect();
    // SAFETY: this test owns a terminated, live UTF-16 path for the duration of the call.
    assert_ne!(unsafe { SetFileAttributesW(wide.as_ptr(), value) }, 0);
}

#[test]
fn offline_attribute_and_cancellation_suppress_all_fields() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let path = root.join("resident.txt");
    fs::write(&path, "local fixture").unwrap();
    assert!(read(root, &path, ALL).permissions.is_some());
    assert_eq!(
        read_live_properties(&guard(root), &path, ALL, &AtomicBool::new(true)),
        LiveProperties::default()
    );
    attributes(path.as_os_str(), FILE_ATTRIBUTE_OFFLINE);
    let offline = read(root, &path, ALL);
    attributes(path.as_os_str(), FILE_ATTRIBUTE_NORMAL);
    assert_eq!(offline, LiveProperties::default());
    assert!(read(root, &path, ALL).permissions.is_some());
}

fn standard_allocation(path: &Path) -> u64 {
    let file = fs::File::open(path).unwrap();
    let mut info = FILE_STANDARD_INFO::default();
    // SAFETY: this live handle and output structure match the information class.
    assert_ne!(
        unsafe {
            GetFileInformationByHandleEx(
                file.as_raw_handle(),
                FileStandardInfo,
                (&raw mut info).cast(),
                size_of::<FILE_STANDARD_INFO>() as u32,
            )
        },
        0
    );
    info.AllocationSize.try_into().unwrap()
}

#[test]
fn ntfs_external_allocation_distinguishes_resident_data_from_external_clusters() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let tiny = root.join("tiny.bin");
    let large = root.join("large.bin");
    fs::write(&tiny, b"abc").unwrap();
    // A multiple of the cluster size with nonrepeating data, also on compressed folders.
    let mut state = 0xfe110a8du32;
    let data: Vec<u8> = (0..1024 * 1024)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state as u8
        })
        .collect();
    fs::write(&large, data).unwrap();
    let request = LivePropertyRequest {
        ntfs_external: true,
        ..Default::default()
    };
    let tiny_ext = read(root, &tiny, request).ntfs_external;
    let large_ext = read(root, &large, request).ntfs_external;
    let tiny_alloc = standard_allocation(&tiny);
    let large_alloc = standard_allocation(&large);
    eprintln!(
        "NTFS resident: standard={tiny_alloc}, external={tiny_ext:?}; nonresident: standard={large_alloc}, external={large_ext:?}"
    );
    assert_eq!(tiny_ext, Some(0));
    assert!(large_alloc >= 1024 * 1024);
    assert_eq!(large_ext, Some(large_alloc));
    assert_eq!(read(root, root, request).ntfs_external, None);
    assert_eq!(
        read(root, &large, LivePropertyRequest::default()).ntfs_external,
        None
    );
}
