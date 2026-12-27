use super::*;
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use sortsize_core::storage_connectors::{
    Capabilities, Page, RemoteEntry,
    credentials::{CredentialVault, StoredSecret, VaultError},
};
use std::time::{Duration, Instant};

struct Listing;

impl RemoteSource for Listing {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            logical_sizes: true,
        }
    }
    fn list(&mut self, folder: &str, _: Option<&str>) -> Result<Page, RemoteError> {
        match folder {
            "opaque-root" => Ok(Page {
                entries: vec![
                    RemoteEntry {
                        id: "denied".into(),
                        name: "Locked".into(),
                        kind: RemoteKind::Directory,
                    },
                    RemoteEntry {
                        id: "item%252f".into(),
                        name: "photo".into(),
                        kind: RemoteKind::File {
                            logical_bytes: Some(19),
                        },
                    },
                ],
                next: None,
            }),
            "denied" => Err(RemoteError::AccessDenied),
            _ => Err(RemoteError::NotFound),
        }
    }
}

fn save_partial(path: &Path) -> String {
    let namespace = account_key("wpd", "native/id");
    let job = Job::default();
    let result = scan(
        path,
        ScanTarget {
            namespace: &namespace,
            root: "opaque-root",
            label: "Phone",
        },
        &mut Listing,
        &job,
    );
    assert!(matches!(result, Ok(Outcome::Saved(_))));
    assert_eq!(job.seen.load(Ordering::Relaxed), 2);
    namespace
}

#[test]
fn offline_inventory_keeps_partial_coverage_and_original_after_root_failure_or_cancel() {
    let dir = tempfile::tempdir().unwrap();
    let ns = save_partial(dir.path());
    for (root, cancel) in [("missing", false), ("opaque-root", true)] {
        let job = Job::default();
        if cancel {
            job.cancel.cancel();
        }
        let other = account_key("webdav", "https://example.test/other/");
        let failed = scan(
            dir.path(),
            ScanTarget {
                namespace: if cancel { &ns } else { &other },
                root,
                label: "Replaced",
            },
            &mut Listing,
            &job,
        );
        assert!(matches!(
            failed,
            Err(Failure::Source(
                RemoteError::Cancelled | RemoteError::NotFound
            ))
        ));
        let saved = read_saved(dir.path()).ok().unwrap();
        assert_eq!(saved.namespace.as_deref(), Some(ns.as_str()));
        let summary = saved.summary.unwrap();
        assert!(!summary.complete());
        assert_eq!(
            (summary.incomplete, summary.known_bytes, summary.files),
            (1, 19, 1)
        );
        assert_eq!(saved.unread, ["Locked"]);
        assert_eq!(saved.root_label, "Phone");
        assert!(
            saved
                .page
                .unwrap()
                .entries
                .iter()
                .any(|e| e.id == "item%252f")
        );
    }
}

pub(crate) struct TestPlatform;
impl slint::platform::Platform for TestPlatform {
    fn create_window_adapter(
        &self,
    ) -> Result<Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError> {
        Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
    }
}

fn wait_for(dialog: &Dialog) {
    let timeout = Instant::now() + Duration::from_secs(8);
    while dialog.state.borrow().pending.is_some() {
        dialog.state.borrow_mut().poll(&dialog.window);
        assert!(Instant::now() < timeout);
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn atelier_source_actions_reopen_offline_clear_login_and_cancel_workers_on_close() {
    use slint::Model;
    slint::platform::set_platform(Box::new(TestPlatform)).unwrap();
    let main = crate::SortSizeWindow::new().unwrap();
    let controller = crate::connect(&main);
    let temp = tempfile::tempdir().unwrap();
    for kind in [Kind::WebDav, Kind::Phone] {
        let dialog = Dialog::new(kind).unwrap();
        let directory = temp.path().join(kind.directory());
        save_partial(&directory);
        dialog.state.borrow_mut().directory = directory;
        controller.borrow_mut().portable_dialogs[kind.index()] = Some(dialog);
    }
    for kind in [Kind::WebDav, Kind::Phone] {
        if kind == Kind::Phone && !cfg!(windows) {
            continue;
        }
        main.invoke_show_add_source();
        let picker = controller
            .borrow()
            .source_dialog
            .as_ref()
            .unwrap()
            .clone_strong();
        picker.invoke_open_provider(kind.index() as i32);
        let state = controller.borrow();
        let dialog = state.portable_dialogs[kind.index()]
            .as_ref()
            .unwrap();
        wait_for(dialog);
        assert_eq!(dialog.window.get_folder_name(), "Phone");
        assert!(dialog.window.get_measurement().ends_with("Locked"));
        assert_eq!(dialog.window.get_rows().row_count(), 2);
        dialog.window.invoke_open_row(0);
        wait_for(dialog);
        assert!(dialog.window.get_has_parent());
        dialog.window.invoke_up_folder();
        wait_for(dialog);
        assert_eq!(dialog.window.get_rows().row_count(), 2);
        if kind == Kind::WebDav {
            dialog.window.set_endpoint("http://invalid.local/".into());
            dialog.window.set_password("test-only-value".into());
            dialog.window.invoke_scan();
            assert!(dialog.window.get_password().is_empty());
            wait_for(dialog);
            assert!(!dialog.window.get_status().is_empty());
            assert_eq!(dialog.window.get_rows().row_count(), 2);
        }
        dialog.window.set_password("test-only-value".into());
        dialog
            .state
            .borrow_mut()
            .start(&dialog.window, true, |_, job| {
                let deadline = Instant::now() + Duration::from_secs(4);
                while !job.cancel.is_cancelled() && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(5));
                }
                assert!(job.cancel.is_cancelled());
                Err(RemoteError::Cancelled.into())
            });
    }
    controller.borrow().close_source_dialogs();
    for dialog in controller.borrow().portable_dialogs.iter().flatten() {
        assert!(dialog.window.get_password().is_empty());
        assert!(dialog.state.borrow().job.cancel.is_cancelled());
        assert!(!dialog.window.window().is_visible());
        dialog.finish();
        assert!(dialog.state.borrow().worker.is_none());
    }
}

#[test]
#[ignore = "requires the local TLS fixture from scripts/qualification/webdav_loopback.py --gui"]
fn gui_webdav_tls_loopback() {
    use slint::Model;
    slint::platform::set_platform(Box::new(TestPlatform)).unwrap();
    let port: u16 = std::env::var("BUNNY_DAV_TEST_PORT")
        .unwrap()
        .parse()
        .unwrap();
    let endpoint = format!("https://127.0.0.1:{port}/fixture/");
    let certificate =
        std::fs::read_to_string(std::env::var_os("BUNNY_DAV_TEST_ROOT_PEM").unwrap()).unwrap();
    let temp = tempfile::tempdir().unwrap();
    let main = crate::SortSizeWindow::new().unwrap();
    let controller = crate::connect(&main);
    let dialog = Dialog::new(Kind::WebDav).unwrap();
    dialog.state.borrow_mut().directory = temp.path().to_owned();
    controller.borrow_mut().portable_dialogs[0] = Some(dialog);
    main.invoke_show_add_source();
    let picker = controller
        .borrow()
        .source_dialog
        .as_ref()
        .unwrap()
        .clone_strong();
    picker.invoke_open_provider(0);
    let state = controller.borrow();
    let dialog = state.portable_dialogs[0].as_ref().unwrap();
    let ui = &dialog.window;
    wait_for(dialog);
    ui.set_endpoint(endpoint.as_str().into());
    ui.set_username("fixture".into());
    ui.set_password("fixture".into());
    ui.invoke_scan();
    wait_for(dialog);
    assert!(!ui.get_status().is_empty(), "untrusted CA was accepted");
    assert_eq!(ui.get_rows().row_count(), 0);
    ui.set_ca_endpoint(ui.get_endpoint());
    ui.set_private_ca(true);
    ui.set_ca_pem(certificate.into());
    ui.set_password("incorrect-test-password".into());
    ui.invoke_scan();
    wait_for(dialog);
    assert!(!ui.get_status().is_empty());
    assert_eq!(ui.get_rows().row_count(), 0);
    ui.set_password("fixture".into());
    ui.invoke_scan();
    assert!(ui.get_password().is_empty());
    wait_for(dialog);
    assert!(ui.get_status().is_empty(), "{}", ui.get_status());
    assert_eq!(ui.get_folder_name(), endpoint.as_str());
    assert_eq!(ui.get_rows().row_count(), 1);
    let folder = ui.get_rows().row_data(0).unwrap();
    assert!(folder.folder);
    assert_eq!(folder.name, "dossier espace");
    ui.invoke_open_row(0);
    wait_for(dialog);
    let file = ui.get_rows().row_data(0).unwrap();
    assert_eq!(file.name, "remise 5%.txt");
    assert_eq!(file.size, dialog.state.borrow().units.format_file(5));
    assert_eq!(
        read_saved(temp.path())
            .ok()
            .unwrap()
            .summary
            .unwrap()
            .known_bytes,
        5
    );
    // Reopen the measurement without credentials or CA trust for the server.
    dialog.close();
    assert!(ui.get_ca_pem().is_empty());
    assert!(!ui.get_private_ca());
    drop(state);
    main.invoke_show_add_source();
    picker.invoke_open_provider(0);
    let state = controller.borrow();
    let dialog = state.portable_dialogs[0].as_ref().unwrap();
    wait_for(dialog);
    assert!(dialog.window.get_endpoint().is_empty());
    assert_eq!(
        dialog.window.get_rows().row_data(0).unwrap().name,
        "dossier espace"
    );
    dialog.finish();
}

#[derive(Default)]
pub(crate) struct MemoryVault(std::sync::Mutex<Option<String>>);

impl CredentialVault for MemoryVault {
    fn put(&self, _: &str, secret: &str) -> Result<(), VaultError> {
        *self.0.lock().unwrap() = Some(secret.to_owned());
        Ok(())
    }
    fn get(&self, _: &str) -> Result<Option<StoredSecret>, VaultError> {
        let saved = self.0.lock().unwrap();
        saved.as_deref().map(StoredSecret::new).transpose()
    }
    fn remove(&self, _: &str) -> Result<(), VaultError> {
        *self.0.lock().unwrap() = None;
        Ok(())
    }
}

#[test]
fn dsm_window_prefills_confirms_and_forgets_without_leaking_the_password() {
    slint::platform::set_platform(Box::new(TestPlatform)).unwrap();
    let temp = tempfile::tempdir().unwrap();
    let owner = crate::SortSizeWindow::new().unwrap();
    let vault = Arc::new(MemoryVault::default());
    vault
        .put(
            "",
            r#"{"endpoint":"https://127.0.0.1:9","user":"tester","folder":"/photo","certificate":null,"password":"stored-value","device":null}"#,
        )
        .unwrap();
    let dialog = Dialog::new(Kind::Dsm).unwrap();
    dialog.state.borrow_mut().directory = temp.path().to_owned();
    dialog.state.borrow_mut().dsm.vault = vault.clone();
    // Opened by the entry of the Extensions tab.
    let controller = crate::connect(&owner);
    controller.borrow_mut().portable_dialogs[Kind::Dsm.index()] = Some(dialog);
    owner.invoke_show_synology();
    let dialog = controller.borrow_mut().portable_dialogs[Kind::Dsm.index()]
        .take()
        .unwrap();
    let ui = &dialog.window;
    wait_for(&dialog);
    assert!(ui.window().is_visible());
    assert_eq!(ui.get_endpoint(), "https://127.0.0.1:9");
    assert_eq!((ui.get_username(), ui.get_folder()), ("tester".into(), "photo".into()));
    assert!(ui.get_remember() && ui.get_saved_password());
    assert!(ui.get_password().is_empty(), "stored password shown");

    // Plain HTTP and another account never reuse the stored password.
    ui.set_endpoint("http://127.0.0.1:9".into());
    ui.invoke_scan();
    assert!(dialog.state.borrow().pending.is_none());
    assert!(!ui.get_status().is_empty());
    ui.set_endpoint("https://127.0.0.1:9".into());
    ui.set_username("someone-else".into());
    ui.set_status("".into());
    ui.invoke_scan();
    assert!(dialog.state.borrow().pending.is_none());
    assert!(!ui.get_status().is_empty());

    // Nothing listens on that port: the typed password is cleared on failure.
    ui.set_username("tester".into());
    ui.set_password("typed-value".into());
    ui.set_code("123 456".into());
    ui.invoke_scan();
    assert!(ui.get_code().is_empty());
    wait_for(&dialog);
    assert!(ui.get_password().is_empty() && !ui.get_status().is_empty());

    // A certificate to confirm is shown untrusted and keeps the masked password.
    ui.set_password("typed-value".into());
    ui.set_trust_certificate(true);
    dialog.state.borrow().dsm.remembered.lock().unwrap().take();
    ui.set_remember(true);
    let shown = vec!["AB"; 32].join(":");
    let fingerprint = Fingerprint::parse(&shown).unwrap();
    dialog.state.borrow_mut().start(ui, true, move |_, _| {
        Ok(Outcome::Certificate {
            fingerprint,
            changed: true,
        })
    });
    wait_for(&dialog);
    assert_eq!(ui.get_certificate(), shown.as_str());
    assert!(!ui.get_trust_certificate());
    assert!(ui.get_remember(), "choice lost during the confirmation");
    assert_eq!(ui.get_password(), "typed-value");

    // Browsing the saved inventory leaves that confirmation pending.
    let notice = ui.get_status();
    assert!(!notice.is_empty());
    dialog.state.borrow_mut().start(ui, false, |_, _| {
        Ok(Outcome::Browsed {
            folder: None,
            offset: 0,
            page: None,
        })
    });
    wait_for(&dialog);
    assert_eq!(ui.get_status(), notice);
    assert_eq!(ui.get_password(), "typed-value");
    assert_eq!(ui.get_certificate(), shown.as_str());

    ui.invoke_forget_connection();
    wait_for(&dialog);
    assert!(vault.0.lock().unwrap().is_none());
    assert!(!ui.get_remember() && !ui.get_saved_password());
    dialog.finish();
    assert!(ui.get_password().is_empty() && ui.get_certificate().is_empty());
}
