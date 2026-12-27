use super::*;
use crate::acquisition::Policy;
use std::{fs, io::Write, process::Command};

const ANY_LOCAL: Policy = Policy {
    same_volume: false,
    explicit_root: true,
};

/// A regular file never raises POLLPRI: it stands for a change that the kernel
/// does not report.
fn silent_source(table: &[u8]) -> (tempfile::NamedTempFile, File) {
    let mut file = tempfile::NamedTempFile::new().unwrap();
    file.write_all(table).unwrap();
    let source = File::open(file.path()).unwrap();
    (file, source)
}

fn with_remote_mount(path: &Path) -> Vec<u8> {
    let mut table = fs::read("/proc/self/mountinfo").unwrap();
    table.extend(
        format!(
            "999999 1 0:999 / {} rw - nfs4 server:/x rw\n",
            path.display()
        )
        .bytes(),
    );
    table
}

#[test]
fn a_silent_change_is_seen_at_the_check_bound() {
    let temp = tempfile::TempDir::new().unwrap();
    let root = fs::canonicalize(temp.path()).unwrap();
    let guard = Guard::open(&root, ANY_LOCAL).unwrap();
    let child = root.join("child");
    let (file, source) = silent_source(&fs::read("/proc/self/mountinfo").unwrap());
    let mut scope = ListingScope::open_source(source, &guard, &root).unwrap();
    fs::write(file.path(), with_remote_mount(&child)).unwrap();
    let allowed = (0..=MAX_CHECKS)
        .take_while(|_| scope.authorize(&guard, &child).is_ok())
        .count();
    assert!(allowed <= MAX_CHECKS as usize);
    // The refusal holds, and other children stay readable.
    assert!(scope.authorize(&guard, &child).is_err());
    assert!(scope.authorize(&guard, &root.join("other")).is_ok());
}

#[test]
fn a_silent_change_is_seen_at_the_age_bound_or_on_another_device() {
    let temp = tempfile::TempDir::new().unwrap();
    let root = fs::canonicalize(temp.path()).unwrap();
    let guard = Guard::open(&root, ANY_LOCAL).unwrap();
    let child = root.join("child");
    let metadata = fs::symlink_metadata(&root).unwrap();
    for by_age in [true, false] {
        let (file, source) = silent_source(&fs::read("/proc/self/mountinfo").unwrap());
        let mut scope = ListingScope::open_source(source, &guard, &root).unwrap();
        scope.set_directory(&metadata);
        fs::write(file.path(), with_remote_mount(&child)).unwrap();
        assert!(scope.confirm(&guard, &child, &metadata).is_ok());
        if by_age {
            std::thread::sleep(MAX_AGE);
            assert!(scope.authorize(&guard, &child).is_err());
        } else {
            let elsewhere = fs::symlink_metadata("/proc").unwrap();
            assert_ne!(elsewhere.dev(), metadata.dev());
            assert!(scope.confirm(&guard, &child, &elsewhere).is_err());
        }
    }
}

#[test]
fn a_scope_covers_only_direct_children_and_a_failed_reading_denies() {
    let temp = tempfile::TempDir::new().unwrap();
    let root = fs::canonicalize(temp.path()).unwrap();
    let guard = Guard::open(&root, ANY_LOCAL).unwrap();
    let (file, source) = silent_source(&fs::read("/proc/self/mountinfo").unwrap());
    let mut scope = ListingScope::open_source(source, &guard, &root).unwrap();
    assert!(scope.authorize(&guard, &root.join("a/b")).is_err());
    assert!(scope.authorize(&guard, Path::new("/etc")).is_err());
    fs::write(file.path(), b"broken").unwrap();
    std::thread::sleep(MAX_AGE);
    assert!(scope.authorize(&guard, &root.join("a")).is_err());
    assert!(scope.authorize(&guard, &root.join("a")).is_err());
}

/// Real mounts, in a private namespace:
/// `unshare -rm TEST_BINARY --ignored --exact NAME --test-threads=1`
#[test]
#[ignore = "needs a private mount namespace"]
fn real_mounts_and_a_renamed_parent_are_refused() {
    let run = |args: &[&str]| {
        assert!(
            Command::new(args[0])
                .args(&args[1..])
                .status()
                .unwrap()
                .success()
        )
    };
    let temp = tempfile::TempDir::new().unwrap();
    let root = fs::canonicalize(temp.path()).unwrap();
    for name in ["d/child", "other/child"] {
        fs::create_dir_all(root.join(name)).unwrap();
    }
    let guard = Guard::open(
        &root,
        Policy {
            same_volume: true,
            ..ANY_LOCAL
        },
    )
    .unwrap();
    let directory = root.join("d");
    let child = directory.join("child");
    let open = || {
        let mut scope = guard.listing_scope(&directory).unwrap();
        scope.set_directory(&fs::symlink_metadata(&directory).unwrap());
        scope
    };
    // A mount is reported by the kernel: refused at the very next check.
    let mut scope = open();
    assert!(scope.authorize(&guard, &child).is_ok());
    run(&["mount", "-t", "tmpfs", "x", child.to_str().unwrap()]);
    assert!(scope.authorize(&guard, &child).is_err());
    run(&["umount", child.to_str().unwrap()]);
    assert!(scope.authorize(&guard, &child).is_ok());
    // A renamed parent is not: the device of the entry gives it away.
    let other = root.join("other");
    run(&[
        "mount",
        "-t",
        "tmpfs",
        "x",
        other.join("child").to_str().unwrap(),
    ]);
    let mut scope = open();
    fs::rename(&directory, root.join("old")).unwrap();
    fs::rename(&other, &directory).unwrap();
    let metadata = fs::symlink_metadata(&child).unwrap();
    assert!(scope.confirm(&guard, &child, &metadata).is_err());
    run(&["umount", child.to_str().unwrap()]);
}
