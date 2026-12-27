use super::*;
use sortsize_core::{
    acquisition::Policy,
    inventory_contract::{EntryId, ScopeCoverage},
};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// Many folders, and one listing larger than several batches.
fn source() -> tempfile::TempDir {
    let source = tempfile::tempdir().unwrap();
    for a in 0..12 {
        for b in 0..6 {
            let folder = source.path().join(format!("d{a}/e{b}"));
            fs::create_dir_all(&folder).unwrap();
            for f in 0..4 {
                fs::write(folder.join(format!("f{f}")), vec![0; a * 10 + b + f]).unwrap();
            }
        }
    }
    let wide = source.path().join("wide");
    fs::create_dir(&wide).unwrap();
    for f in 0..2_000 {
        fs::write(wide.join(format!("w{f}")), b"wide").unwrap();
    }
    source
}

fn start(root: &Path) -> DirectScan {
    // A short pause after each batch lets the test cancel in the middle.
    DirectScan::start_with_test_pacing(
        Guard::open(root, Policy::default()).unwrap(),
        CollectionOptions::default(),
        tempfile::tempdir().unwrap(),
        256 << 20,
        Arc::new(|| (Duration::from_millis(1), None)),
    )
    .unwrap()
}

fn wait(scan: &DirectScan) -> DirectStatus {
    let deadline = Instant::now() + Duration::from_secs(60);
    while scan.status() == DirectStatus::Running {
        assert!(Instant::now() < deadline, "scan did not stop");
        std::thread::sleep(Duration::from_millis(1));
    }
    scan.status()
}

fn cancel_after(scan: &DirectScan, entries: u64) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while scan.status() == DirectStatus::Running && scan.tree().read().unwrap().len() < entries {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_micros(200));
    }
    scan.cancel();
    assert_eq!(wait(scan), DirectStatus::Cancelled);
}

fn rows(scan: &DirectScan) -> BTreeSet<(PathBuf, Option<u64>)> {
    let tree = scan.tree().read().unwrap();
    let mut out = BTreeSet::new();
    let mut folders = vec![EntryId(0)];
    while let Some(folder) = folders.pop() {
        let mut after = None;
        loop {
            let page = tree.children(folder, after, 200, false).unwrap();
            for row in page.rows {
                if row.kind == crate::inventory::Kind::Directory {
                    folders.push(row.id);
                }
                assert!(
                    out.insert((row.path, row.logical)),
                    "an entry was kept twice"
                );
            }
            if !page.more {
                break;
            }
            after = page.next;
        }
    }
    out
}

#[test]
fn repeated_interruptions_give_the_same_inventory_as_one_scan() {
    let source = source();
    let whole = start(source.path());
    assert_eq!(wait(&whole), DirectStatus::Finished);
    let expected = rows(&whole);
    let measure = whole.tree().read().unwrap().summary().measure;
    drop(whole);

    let mut scan = start(source.path());
    let mut interrupted_listing = false;
    for entries in [2, 60, 400, 900, 1_600] {
        cancel_after(&scan, entries);
        assert!(scan.is_resumable());
        let kept = rows(&scan);
        {
            let tree = scan.tree().read().unwrap();
            let mut unfinished = 0;
            tree.visit_unfinished(&mut |folder| {
                unfinished += 1;
                interrupted_listing |= folder.sequence != 0;
                Ok(())
            })
            .unwrap();
            assert_eq!(unfinished, tree.summary().pending_directories);
        }
        scan.resume().unwrap();
        assert!(rows(&scan).is_superset(&kept));
    }
    assert!(interrupted_listing, "no listing was cut in the middle");
    assert_eq!(wait(&scan), DirectStatus::Finished);
    assert!(!scan.is_resumable());
    assert_eq!(rows(&scan), expected);
    let tree = scan.tree().read().unwrap();
    let summary = tree.summary();
    assert_eq!(summary.coverage, ScopeCoverage::Complete);
    assert_eq!(summary.measure, measure);
    assert_eq!((summary.duplicate_observations, summary.errors), (0, 0));
    assert!(tree.replay().is_ok());
}

#[test]
fn only_a_cancelled_scan_of_the_same_source_resumes() {
    let parent = tempfile::tempdir().unwrap();
    let root = parent.path().join("source");
    fs::rename(source().keep(), &root).unwrap();
    let mut scan = start(&root);
    assert!(scan.resume().is_err());
    cancel_after(&scan, 20);
    let kept = rows(&scan);
    // Another folder at the same path is not the authorized source.
    let away = parent.path().join("away");
    fs::rename(&root, &away).unwrap();
    assert!(scan.resume().is_err());
    fs::create_dir(&root).unwrap();
    assert!(scan.resume().is_err());
    assert_eq!(scan.status(), DirectStatus::Cancelled);
    assert_eq!(rows(&scan), kept);
    // Back in place, it can go on.
    fs::remove_dir(&root).unwrap();
    fs::rename(&away, &root).unwrap();
    scan.resume().unwrap();
    assert_eq!(wait(&scan), DirectStatus::Finished);
    assert!(scan.resume().is_err());
}

#[test]
fn changes_during_the_interruption_stay_consistent() {
    let source = source();
    let mut scan = start(source.path());
    cancel_after(&scan, 100);
    let mut unread = Vec::new();
    scan.tree()
        .read()
        .unwrap()
        .visit_unfinished(&mut |folder| {
            if folder.sequence == 0 && folder.id != EntryId(0) {
                unread.push(folder.path);
            }
            Ok(())
        })
        .unwrap();
    // An unread folder replaced by another one is reported, never followed.
    let replaced = unread.pop().expect("an unread folder");
    fs::rename(&replaced, source.path().join("retired")).unwrap();
    fs::create_dir(&replaced).unwrap();
    fs::write(replaced.join("new"), b"new").unwrap();
    scan.resume().unwrap();
    assert_eq!(wait(&scan), DirectStatus::Finished);
    assert!(
        !rows(&scan)
            .iter()
            .any(|(path, _)| path == &replaced.join("new"))
    );
    let summary = scan.tree().read().unwrap().summary();
    assert_eq!(summary.coverage, ScopeCoverage::Partial);
    assert_eq!(summary.detached_directories, 1);
}
