//! RC4 (user tests, item 8): owners are collected and shown by account name
//! without ticking a box, everywhere an owner is shown, and the choices are
//! remembered.
use super::*;
use slint::{
    Model,
    platform::{
        Platform, WindowAdapter,
        software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
    },
};
use std::time::{Duration, Instant};

struct TestPlatform(Rc<MinimalSoftwareWindow>);
impl Platform for TestPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

fn platform() {
    crate::test_gate::hold();
    slint::platform::set_platform(Box::new(TestPlatform(MinimalSoftwareWindow::new(
        RepaintBufferType::NewBuffer,
    ))))
    .unwrap();
}

fn wait(
    host: &Rc<RefCell<Host>>,
    w: &SortSizeWindow,
    c: &Rc<RefCell<Controller>>,
    what: &str,
    predicate: impl Fn(&Host) -> bool,
) {
    let end = Instant::now() + Duration::from_secs(30);
    loop {
        host.borrow_mut().poll(w, &c.borrow());
        assert!(w.get_errors().is_empty(), "{}", w.get_errors());
        if predicate(&host.borrow()) {
            return;
        }
        assert!(
            Instant::now() < end,
            "{what}: status={} {}",
            w.get_status(),
            test_wait_state(&host.borrow())
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn first_start_and_old_settings_show_owners_by_name_and_choices_are_remembered() {
    platform();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("sortsize/display-v1.conf");
    // First start (no file), then an RC3 file that never wrote the new keys.
    for legacy in [None, Some("version=2\nunits=binary\nhidden_columns=\nlanguage=fr\n")] {
        if let Some(text) = legacy {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, text).unwrap();
        }
        let (preferences, status) = crate::preferences_store::load(&path);
        assert_eq!(status, 0);
        let (w, c) = crate::new_session(preferences, Some("en".into())).unwrap();
        let h = connect(&w, &c).unwrap();
        assert!(w.get_collect_owner(), "owners collected by default");
        assert!(w.get_resolve_owner(), "account names shown by default");
        assert!(w.get_collect_allocation());
        assert!(w.get_map_relief(), "3D relief on by default");
        assert!(!w.get_map_show_free());
        assert_eq!(w.get_map_depth(), 1);
        // Loading never writes the file.
        assert_eq!(std::fs::read_to_string(&path).ok().as_deref(), legacy);
        drop(h);
        drop(w);
        drop(c);
    }
    // Every choice is turned off or changed, then the window is reopened.
    let (w, c) =
        crate::new_session(crate::preferences_store::load(&path).0, Some("en".into())).unwrap();
    let h = connect(&w, &c).unwrap();
    c.borrow_mut().preference_store =
        Some(crate::preferences_store::Store::start(path.clone()).unwrap());
    w.set_collect_owner(false);
    w.invoke_remember_view_options();
    w.set_resolve_owner(false);
    w.invoke_owner_resolution_changed();
    w.invoke_remember_view_options();
    w.set_collect_allocation(false);
    w.set_map_relief(false);
    w.set_map_show_free(true);
    w.invoke_remember_view_options();
    w.invoke_set_map_depth(3);
    w.set_distribution_mode(3);
    w.invoke_distribution_mode_changed(3);
    assert_eq!(h.borrow().service.lane.lock().unwrap().map_depth, 3);
    c.borrow_mut().preference_store = None; // flushes the last write
    drop(h);
    drop(w);
    drop(c);
    let (saved, status) = crate::preferences_store::load(&path);
    assert_eq!(status, 0);
    let (w, c) = crate::new_session(saved, Some("en".into())).unwrap();
    let h = connect(&w, &c).unwrap();
    assert!(!w.get_collect_owner() && !w.get_resolve_owner() && !w.get_collect_allocation());
    assert!(!w.get_map_relief() && w.get_map_show_free());
    assert_eq!((w.get_map_depth(), w.get_distribution_mode()), (3, 3));
    assert_eq!(h.borrow().service.lane.lock().unwrap().map_depth, 3);
    // Ticked again: remembered as well.
    c.borrow_mut().preference_store =
        Some(crate::preferences_store::Store::start(path.clone()).unwrap());
    w.set_collect_owner(true);
    w.set_resolve_owner(true);
    w.set_map_relief(true);
    w.invoke_remember_view_options();
    c.borrow_mut().preference_store = None;
    let reopened = crate::preferences_store::load(&path).0;
    assert!(reopened.scan.owners && reopened.scan.owner_names && reopened.view.relief);
    assert!(!reopened.scan.allocation && reopened.view.free_space);
    // "Reset display" restores the Treemap options, not what a scan collects.
    w.invoke_reset_display();
    assert!(w.get_map_relief() && !w.get_map_show_free());
    assert_eq!((w.get_map_depth(), w.get_distribution_mode()), (1, 0));
    assert_eq!(h.borrow().service.lane.lock().unwrap().map_depth, 1);
    assert!(w.get_collect_owner() && !w.get_collect_allocation());
    let preferences = c.borrow().preferences.clone();
    assert_eq!(preferences.view, crate::display_preferences::ViewChoices::default());
    assert!(preferences.scan.owners && !preferences.scan.allocation);
}

/// The account name of the owner of `path`, from an independent source.
fn expected_owner(path: &std::path::Path) -> String {
    #[cfg(windows)]
    {
        let oracle = std::process::Command::new("powershell.exe")
            .env_remove("PSModulePath")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "[Console]::OutputEncoding=[Text.Encoding]::UTF8; (Get-Acl -LiteralPath $env:BUNNY_OWNER_FIXTURE).Owner",
            ])
            .env("BUNNY_OWNER_FIXTURE", path)
            .output()
            .unwrap();
        assert!(oracle.status.success());
        String::from_utf8_lossy(&oracle.stdout)
            .trim()
            .trim_start_matches('\u{feff}')
            .to_owned()
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt;
        let uid = std::fs::symlink_metadata(path).unwrap().uid();
        std::fs::read_to_string("/etc/passwd")
            .unwrap()
            .lines()
            .find_map(|line| {
                let fields: Vec<_> = line.split(':').collect();
                (fields.get(2)?.parse::<u32>().ok()? == uid).then(|| fields[0].to_owned())
            })
            .unwrap_or_else(|| format!("uid:{uid}"))
    }
}

#[cfg(any(windows, target_os = "linux"))]
#[test]
fn distribution_by_owner_and_recorded_owners_show_account_names_by_default() {
    platform();
    let (w, c) = crate::new_session(Default::default(), Some("en".into())).unwrap();
    let h = connect(&w, &c).unwrap();
    // Same explicit resource profile as the other functional fixtures.
    w.invoke_memory_select(1);
    wait(&h, &w, &c, "resource profile", |_| {
        sortsize_core::resources::Governor::global().usage().limits.requested
            == MemoryMode::Entries50k
    });
    let _visibility = TestWindowVisibility::new(&w);
    w.show().unwrap();
    w.window().set_size(slint::LogicalSize::new(1200., 800.));
    let fixture = tempfile::tempdir().unwrap();
    let source = fixture.path().join("source");
    std::fs::create_dir_all(&source).unwrap();
    for n in 0..5 {
        std::fs::write(source.join(format!("file-{n}")), [7; 4096]).unwrap();
    }
    let expected = expected_owner(&source.join("file-0"));
    w.set_scan_path(c.borrow_mut().path_input.select(source.clone()).into());
    w.invoke_start_scan();
    wait(&h, &w, &c, "scan", |h| {
        h.current
            .as_ref()
            .is_some_and(|p| !p.busy && p.measure_ready)
    });
    assert!(
        h.borrow()
            .current
            .as_ref()
            .unwrap()
            .owners
            .iter()
            .any(|o| matches!(o.id, sortsize_core::MetadataValue::Known { .. })),
        "owners recorded by the scan without ticking a box"
    );
    w.invoke_show_distribution();
    w.set_distribution_mode(3);
    w.invoke_distribution_mode_changed(3);
    let first_label = |w: &SortSizeWindow| {
        w.get_distribution_rows()
            .row_data(0)
            .map(|r| r.label.to_string())
            .unwrap_or_default()
    };
    wait(&h, &w, &c, "distribution names", |_| first_label(&w) == expected);
    // Unticked: identifiers again, in the Distribution as in the table.
    w.set_resolve_owner(false);
    w.invoke_owner_resolution_changed();
    wait(&h, &w, &c, "distribution identifiers", |_| {
        let label = first_label(&w);
        !label.is_empty() && label != expected
    });
    #[cfg(windows)]
    assert!(first_label(&w).starts_with("S-1-"), "{}", first_label(&w));
    w.set_resolve_owner(true);
    w.invoke_owner_resolution_changed();
    wait(&h, &w, &c, "distribution names again", |_| first_label(&w) == expected);
    // A saved measure shows the owners its scan recorded, named as well:
    // never "Show account names" ticked yet identifiers left on screen.
    h.borrow_mut().owner_live_source = false;
    h.borrow_mut().owner_request = None;
    wait(&h, &w, &c, "recorded owner names", |_| {
        w.get_details().iter().any(|r| r.owner == expected.as_str())
    });
    // The status line under the folders is empty once every name arrived.
    wait(&h, &w, &c, "quiet status", |_| w.get_owner_status().is_empty());
}
