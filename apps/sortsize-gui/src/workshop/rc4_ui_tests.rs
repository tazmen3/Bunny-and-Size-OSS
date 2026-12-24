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

    // The cancelled presentation offers a new scan (never a resume).
    Host::show_cancelled(
        &mut host.borrow_mut().current,
        &window,
        false,
        sortsize_core::inventory_contract::GenerationId(1),
    );
    assert!(window.get_scan_relaunch_available());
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
