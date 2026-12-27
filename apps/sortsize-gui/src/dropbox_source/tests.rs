use super::*;
use crate::portable_source::tests::{MemoryVault, TestPlatform};
use slint::Model;
use sortsize_core::storage_connectors::{Capabilities, Page, RemoteEntry, RemoteSource, TreePage};
use std::time::Instant;

struct Listing;

impl RemoteSource for Listing {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            logical_sizes: true,
        }
    }
    fn list(&mut self, folder: &str, _: Option<&str>) -> Result<Page, RemoteError> {
        match folder {
            "" => Ok(Page {
                entries: vec![
                    RemoteEntry {
                        id: "id:team".into(),
                        name: "Équipe".into(),
                        kind: RemoteKind::Directory,
                    },
                    RemoteEntry {
                        id: "id:photo".into(),
                        name: "photo.jpg".into(),
                        kind: RemoteKind::File {
                            logical_bytes: Some(19),
                        },
                    },
                ],
                next: None,
            }),
            _ => Err(RemoteError::AccessDenied),
        }
    }
}

fn wait_for(dialog: &Dialog) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while dialog.state.borrow().receiver.is_some() {
        assert!(Instant::now() < deadline, "Dropbox job still running");
        std::thread::sleep(Duration::from_millis(5));
        dialog.state.borrow_mut().poll(&dialog.window);
    }
}

#[test]
fn progress_tells_a_pause_from_a_running_scan() {
    let job = Job::default();
    let starting = progress(&job);
    job.seen.store(42, Ordering::Relaxed);
    assert!(progress(&job).contains("42"));
    job.waiting.store(true, Ordering::Relaxed);
    let paused = progress(&job);
    assert!(!paused.contains("42") && paused != starting);
}

#[test]
fn dropbox_opens_from_extensions_names_unread_folders_and_forgets_offline() {
    slint::platform::set_platform(Box::new(TestPlatform)).unwrap();
    let temp = tempfile::tempdir().unwrap();
    let namespace = account_key("dropbox", "dbid:tester");
    let seen = AtomicU64::new(0);
    inventory(temp.path(), &namespace)
        .ok()
        .unwrap()
        .scan(
            &mut Counted {
                source: &mut Listing,
                seen: &seen,
            },
            "",
            "Dropbox",
            &CancellationToken::default(),
        )
        .ok()
        .unwrap();
    assert_eq!(seen.load(Ordering::Relaxed), 2);

    let vault = Arc::new(MemoryVault::default());
    vault
        .put("", &format!("app_key\n{namespace}\nstored-token"))
        .unwrap();
    let dialog = Dialog::new().unwrap();
    dialog.state.borrow_mut().directory = temp.path().to_owned();
    dialog.state.borrow_mut().vault = vault.clone();
    let owner = crate::SortSizeWindow::new().unwrap();
    let controller = crate::connect(&owner);
    controller.borrow_mut().dropbox_dialog = Some(dialog);
    owner.invoke_show_dropbox();
    let dialog = controller.borrow_mut().dropbox_dialog.take().unwrap();
    let ui = &dialog.window;
    wait_for(&dialog);
    assert!(ui.window().is_visible() && ui.get_connected());
    assert!(
        ui.get_measurement().contains("Équipe"),
        "unread folder not named: {}",
        ui.get_measurement()
    );
    assert_eq!(ui.get_rows().row_count(), 2);

    // No server is involved: only the secret goes, the inventory stays.
    ui.invoke_forget();
    wait_for(&dialog);
    assert!(vault.get("").unwrap().is_none());
    assert!(!ui.get_connected() && !ui.get_status().is_empty());
    assert_eq!(ui.get_rows().row_count(), 2);
    dialog.close();
    owner.window().hide().unwrap();
    dialog.show(
        owner.window(),
        0,
        crate::presentation::Context::default(),
        Units::default(),
    );
    wait_for(&dialog);
    assert!(!ui.get_connected());
    assert_eq!(ui.get_rows().row_count(), 2);

    // Without a key in the build, the typed one is used.
    dialog.state.borrow_mut().built_in_key = "";
    ui.set_app_key(" typed-key ".into());
    assert_eq!(dialog.state.borrow().connection_key(ui), "typed-key");
    // With one, nothing is asked and a key typed earlier no longer counts.
    dialog.state.borrow_mut().built_in_key = "project-key";
    dialog.show(
        owner.window(),
        0,
        crate::presentation::Context::default(),
        Units::default(),
    );
    wait_for(&dialog);
    assert!(ui.get_built_in_key() && !ui.get_connected());
    assert_eq!(dialog.state.borrow().connection_key(ui), "project-key");
    // A connection made with another key keeps it for renewal and revocation.
    let personal = format!("personal-key\n{namespace}\nstored-token");
    vault.put("", &personal).unwrap();
    let profile = Profile::load(&*vault).ok().unwrap().unwrap();
    assert_eq!(profile.app_key, "personal-key");
    dialog.close();
}

#[test]
fn a_key_put_in_the_build_is_accepted_by_the_connector() {
    assert!(BUILT_IN_KEY.is_empty() || DropboxOAuth::new(BUILT_IN_KEY).is_ok());
}

#[test]
fn a_whole_tree_reaches_the_scan_and_the_progress() {
    struct Whole;
    impl RemoteSource for Whole {
        fn capabilities(&self) -> Capabilities {
            Capabilities::default()
        }
        fn list(&mut self, _: &str, _: Option<&str>) -> Result<Page, RemoteError> {
            Err(RemoteError::Unavailable)
        }
        fn tree(&mut self, _: &str, cursor: Option<&str>) -> Option<Result<TreePage, RemoteError>> {
            Some(match cursor {
                None => Ok(TreePage {
                    entries: vec![sortsize_core::storage_connectors::TreeEntry {
                        path: "/a".into(),
                        item: None,
                        unread: false,
                    }],
                    next: Some("next".into()),
                }),
                Some(_) => Err(RemoteError::Unavailable),
            })
        }
    }
    let seen = AtomicU64::new(0);
    let mut counted = Counted {
        source: &mut Whole,
        seen: &seen,
    };
    assert!(matches!(counted.tree("", None), Some(Ok(_))));
    assert_eq!(seen.load(Ordering::Relaxed), 1);
    // Listing starts again folder by folder, and so does the count.
    assert!(matches!(counted.tree("", Some("next")), Some(Err(_))));
    assert_eq!(seen.load(Ordering::Relaxed), 0);
}
