//! RC4 checks on Slint's software window and the native inventory service:
//! relaunch after a cancellation (bilan 7) and the partial note (bilan 5).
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

fn await_page(
    host: &Rc<RefCell<Host>>,
    window: &SortSizeWindow,
    controller: &Rc<RefCell<Controller>>,
) {
    let epoch = host.borrow().epoch;
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        host.borrow_mut().poll(window, &controller.borrow());
        assert!(window.get_errors().is_empty(), "{}", window.get_errors());
        if host.borrow().current.as_ref().is_some_and(|page| {
            page.epoch == epoch && !page.busy && page.measure_ready && page.sort_index >= 0
        }) {
            return;
        }
        assert!(Instant::now() < deadline, "RC4 UI timed out: {}", window.get_status());
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn rc4_relaunch_after_cancel_scans_the_same_location_again_and_complete_pages_have_no_note() {
    crate::test_gate::hold();
    let adapter = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(TestPlatform(adapter.clone()))).unwrap();
    let (window, controller) = crate::new_session(Default::default(), Some("en".into())).unwrap();
    let host = connect(&window, &controller).unwrap();
    let fixture = tempfile::tempdir().unwrap();
    let source = fixture.path().join("source");
    std::fs::create_dir_all(source.join("folder")).unwrap();
    std::fs::write(source.join("folder/file"), [0; 12]).unwrap();
    let shown = controller
        .borrow_mut()
        .path_input
        .select(source.clone());
    window.set_scan_path(shown.clone().into());
    assert!(!window.get_scan_relaunch_available());
    window.invoke_start_scan();
    // A started scan records its location; nothing is offered while it runs.
    assert!(!window.get_scan_relaunch_available());
    assert_eq!(window.get_scan_relaunch_path().as_str(), shown);
    await_page(&host, &window, &controller);
    // A complete folder needs no explanation.
    assert!(window.get_partial_note().is_empty());
    assert_eq!(window.get_unread_folders().row_count(), 0);

    // Without a partial scan in memory, only a new scan is offered.
    Host::show_cancelled(
        &mut host.borrow_mut().current,
        &window,
        false,
        false,
        sortsize_core::inventory_contract::GenerationId(1),
    );
    assert!(window.get_scan_relaunch_available());
    assert!(!window.get_scan_resume_available());
    assert!(!window.get_busy());
    // The user looked elsewhere: the button relaunches the cancelled location.
    window.set_scan_path("".into());
    window.invoke_relaunch_scan();
    assert_eq!(window.get_scan_path().as_str(), shown);
    assert_eq!(host.borrow().requested.as_deref(), Some(source.as_path()));
    assert!(!window.get_scan_relaunch_available());
    await_page(&host, &window, &controller);
    assert_eq!(
        window
            .get_details()
            .iter()
            .map(|row| row.name.to_string())
            .collect::<Vec<_>>(),
        ["folder"]
    );
}

#[test]
fn rc4_partial_note_lists_unread_folders_and_closes_with_its_rows() {
    crate::test_gate::hold();
    let adapter = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(TestPlatform(adapter.clone()))).unwrap();
    let (window, _controller) = crate::new_session(Default::default(), Some("en".into())).unwrap();
    let note = partial_note::PartialNote {
        text: "Partial: 2 folders not read (access denied)".into(),
        rows: vec![
            crate::UnreadFolderRow {
                path: r"D:\System Volume Information".into(),
                reason: "Access denied".into(),
            },
            crate::UnreadFolderRow {
                path: r"D:\found.000".into(),
                reason: "Access denied".into(),
            },
        ],
        more: String::new(),
        admin_hint: true,
    };
    partial_note::show(&window, &note);
    assert_eq!(window.get_partial_note().as_str(), note.text);
    assert_eq!(window.get_unread_folders().row_count(), 2);
    assert!(window.get_unread_admin_hint());
    assert!(!window.get_unread_open(), "the list opens on request only");
    window.set_unread_open(true);
    // The next complete page removes the note and its list.
    partial_note::show(&window, &Default::default());
    assert!(window.get_partial_note().is_empty());
    assert_eq!(window.get_unread_folders().row_count(), 0);
    assert!(!window.get_unread_admin_hint());
    assert!(!window.get_unread_open());
}

/// A source large enough to be cancelled in the middle at 20 ms per batch.
fn wide_source(root: &std::path::Path) {
    for d in 0..60 {
        let folder = root.join(format!("d{d:02}"));
        std::fs::create_dir_all(&folder).unwrap();
        for f in 0..5 {
            std::fs::write(folder.join(format!("f{f}")), [0; 10]).unwrap();
        }
    }
}

fn poll_until(
    host: &Rc<RefCell<Host>>,
    window: &SortSizeWindow,
    controller: &Rc<RefCell<Controller>>,
    what: &str,
    ready: impl Fn() -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        host.borrow_mut().poll(window, &controller.borrow());
        if ready() {
            return;
        }
        assert!(Instant::now() < deadline, "{what}: {} {}", window.get_status(), window.get_errors());
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Start a slow scan of `source` and cancel it once its first folders show.
fn cancelled_scan(
    host: &Rc<RefCell<Host>>,
    window: &SortSizeWindow,
    controller: &Rc<RefCell<Controller>>,
    source: &std::path::Path,
) {
    host.borrow().service.lane.lock().unwrap().tick_delay = Duration::from_millis(20);
    let shown = controller.borrow_mut().path_input.select(source.to_path_buf());
    window.set_scan_path(shown.into());
    window.invoke_start_scan();
    poll_until(host, window, controller, "first page", || {
        window.get_details().row_count() != 0
    });
    assert!(!window.get_scan_resume_available());
    window.invoke_cancel_scan();
    poll_until(host, window, controller, "cancellation", || {
        window.get_scan_resume_available() && !window.get_busy()
    });
    assert!(window.get_scan_relaunch_available());
}

#[test]
fn a_cancelled_scan_resumes_and_says_it_was_done_in_two_parts() {
    crate::test_gate::hold();
    let adapter = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(TestPlatform(adapter.clone()))).unwrap();
    let (window, controller) = crate::new_session(Default::default(), Some("en".into())).unwrap();
    let host = connect(&window, &controller).unwrap();
    let fixture = tempfile::tempdir().unwrap();
    let source = fixture.path().join("source");
    wide_source(&source);
    cancelled_scan(&host, &window, &controller, &source);
    let partial = host.borrow().current.as_ref().map(|page| page.root_measure);
    assert!(
        partial.flatten().is_none_or(|measure| measure.files < 300),
        "the scan ended before its cancellation"
    );

    // Interrupt a second time, then go to the end.
    window.invoke_resume_scan();
    assert!(!window.get_scan_resume_available());
    assert!(window.get_busy());
    window.invoke_cancel_scan();
    poll_until(&host, &window, &controller, "second cancellation", || {
        window.get_scan_resume_available() && !window.get_busy()
    });
    window.invoke_resume_scan();
    await_page(&host, &window, &controller);
    let measure = host.borrow().current.as_ref().unwrap().root_measure.unwrap();
    assert_eq!((measure.files, measure.directories), (300, 60));
    assert_eq!(measure.logical, Some(3_000));
    assert!(window.get_partial_note().is_empty());
    assert!(!window.get_scan_resume_available());
    assert!(
        window.get_workshop_scope_detail().contains("Scan interrupted on "),
        "{}",
        window.get_workshop_scope_detail()
    );

    // A scan from the beginning no longer mentions an interruption.
    host.borrow().service.lane.lock().unwrap().tick_delay = Duration::ZERO;
    window.invoke_start_scan();
    await_page(&host, &window, &controller);
    assert!(!window.get_workshop_scope_detail().contains("interrupted"));
}

#[test]
fn a_replaced_source_is_refused_and_leaves_the_partial_scan_and_scan_again() {
    crate::test_gate::hold();
    let adapter = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(TestPlatform(adapter.clone()))).unwrap();
    let (window, controller) = crate::new_session(Default::default(), Some("en".into())).unwrap();
    let host = connect(&window, &controller).unwrap();
    let fixture = tempfile::tempdir().unwrap();
    let source = fixture.path().join("source");
    wide_source(&source);
    cancelled_scan(&host, &window, &controller, &source);
    std::fs::rename(&source, fixture.path().join("away")).unwrap();
    std::fs::create_dir(&source).unwrap();
    std::fs::write(source.join("other"), b"other").unwrap();

    window.invoke_resume_scan();
    poll_until(&host, &window, &controller, "refusal", || {
        window.get_scan_relaunch_available()
            && !window.get_busy()
            && window.get_details().row_count() != 0
    });
    assert!(
        window.get_errors().contains("cannot be resumed"),
        "{}",
        window.get_errors()
    );
    assert!(!window.get_scan_resume_available());
    assert!(window.get_details().iter().all(|row| row.name != "other"));

    window.invoke_relaunch_scan();
    await_page(&host, &window, &controller);
    let measure = host.borrow().current.as_ref().unwrap().root_measure.unwrap();
    assert_eq!((measure.files, measure.directories), (1, 0));
}

/// Waits for the refusal of the current scan request.
fn await_refusal(
    host: &Rc<RefCell<Host>>,
    window: &SortSizeWindow,
    controller: &Rc<RefCell<Controller>>,
) {
    poll_until(host, window, controller, "the scan was not refused", || {
        !window.get_errors().is_empty() && !window.get_busy()
    });
}

#[test]
fn retry_scans_again_once_a_missing_source_is_back() {
    crate::test_gate::hold();
    let adapter = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(TestPlatform(adapter.clone()))).unwrap();
    let (window, controller) = crate::new_session(Default::default(), Some("en".into())).unwrap();
    let host = connect(&window, &controller).unwrap();
    let fixture = tempfile::tempdir().unwrap();
    let source = fixture.path().join("usb");
    let away = fixture.path().join("unplugged");
    std::fs::create_dir_all(source.join("folder")).unwrap();
    std::fs::write(source.join("folder/file"), [0; 12]).unwrap();
    for fast in [false, true] {
        window.set_scan_fast_mode(fast);
        std::fs::rename(&source, &away).unwrap();
        let shown = controller.borrow_mut().path_input.select(source.clone());
        window.set_scan_path(shown.into());
        window.invoke_start_scan();
        await_refusal(&host, &window, &controller);

        // Still missing: the refusal is reported again, never swallowed.
        let refused = host.borrow().epoch;
        window.invoke_workshop_retry();
        assert!(host.borrow().epoch > refused, "Retry did not start a scan");
        await_refusal(&host, &window, &controller);

        // Back again: Retry alone completes the scan, with the same mode.
        std::fs::rename(&away, &source).unwrap();
        window.invoke_workshop_retry();
        assert_eq!(window.get_errors(), "");
        assert_eq!(window.get_scan_fast_mode(), fast);
        await_page(&host, &window, &controller);
        assert_eq!(window.get_details().row_count(), 1);

        // A completed page is not a failed scan: Retry starts nothing.
        let complete = host.borrow().epoch;
        window.invoke_workshop_retry();
        assert_eq!(host.borrow().epoch, complete);
    }
}
