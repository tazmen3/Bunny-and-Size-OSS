//! Explicit WebDAV, Synology DSM and Windows Portable Devices inventory sessions.
mod dsm;

use crate::{
    PortableSourceWindow, WorkshopTheme,
    presentation::Context,
    remote_cache::{self, Counted, Disk},
    units::Units,
};
use slint::{ComponentHandle, Timer, TimerMode};
#[cfg(windows)]
use sortsize_core::storage_connectors::wpd;
use sortsize_core::{
    CancellationToken,
    storage_connectors::{
        RemoteError, RemoteKind, RemoteSource,
        credentials::SystemCredentialVault,
        dsm::{ConnectError, Fingerprint},
        webdav::WebDavClient,
    },
};
use sortsize_store::remote_inventory::{
    BROWSE_PAGE, Entry, FolderPage, ScanError, Summary, account_key,
};
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::Duration,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Phone,
    WebDav,
    Dsm,
}

impl Kind {
    fn directory(self) -> &'static str {
        match self {
            Self::Phone => "wpd",
            Self::WebDav => "webdav",
            Self::Dsm => "dsm",
        }
    }

    /// Number used by the source picker and by the dialog slots.
    pub(super) fn index(self) -> usize {
        match self {
            Self::WebDav => 0,
            Self::Phone => 1,
            Self::Dsm => 2,
        }
    }

    pub(super) fn from_index(index: i32) -> Option<Self> {
        [Self::WebDav, Self::Phone, Self::Dsm]
            .into_iter()
            .find(|kind| i32::try_from(kind.index()) == Ok(index))
    }
}

enum Failure {
    Local,
    Vault,
    Source(RemoteError),
    Connect(ConnectError),
}

impl From<ConnectError> for Failure {
    fn from(error: ConnectError) -> Self {
        Self::Connect(error)
    }
}

impl From<Disk> for Failure {
    fn from(_: Disk) -> Self {
        Self::Local
    }
}

impl From<RemoteError> for Failure {
    fn from(error: RemoteError) -> Self {
        Self::Source(error)
    }
}

impl From<ScanError> for Failure {
    fn from(error: ScanError) -> Self {
        match error {
            ScanError::Store(_) => Self::Local,
            ScanError::Source(e) => Self::Source(e),
        }
    }
}

impl Failure {
    fn message(self) -> &'static str {
        match self {
            Self::Local => tr!("Could not open or save the local inventory."),
            Self::Vault => tr!("The system credential store is unavailable or locked."),
            Self::Connect(error) => dsm::message(error),
            Self::Source(RemoteError::AccessDenied) => tr!("Access denied"),
            Self::Source(RemoteError::Authentication) => {
                tr!("Authentication failed. Check your credentials.")
            }
            Self::Source(RemoteError::Cancelled) => {
                tr!("Scan cancelled. Your previous inventory is available.")
            }
            Self::Source(RemoteError::InvalidResponse) => {
                tr!("Invalid source address or metadata.")
            }
            Self::Source(RemoteError::RateLimited { .. }) => {
                tr!("Too many requests. Try again later.")
            }
            Self::Source(RemoteError::Unavailable | RemoteError::NotFound) => {
                tr!("Source unavailable. Check the connection.")
            }
        }
    }
}

#[derive(Default)]
struct Saved {
    namespace: Option<String>,
    summary: Option<Summary>,
    unread: Vec<String>,
    root_label: String,
    page: Option<FolderPage>,
}

fn read_saved(dir: &Path) -> Result<Saved, Failure> {
    let Some(namespace) = remote_cache::saved_namespace(dir)? else {
        return Ok(Saved::default());
    };
    let store = remote_cache::inventory(dir, &namespace)?;
    saved_view(&store, &namespace)
}

fn saved_view(
    store: &sortsize_store::remote_inventory::Inventory,
    namespace: &str,
) -> Result<Saved, Failure> {
    let summary = store
        .summary()
        .map_err(|_| Failure::Local)?
        .map(|(_, summary)| summary);
    let unread = store
        .unread(remote_cache::UNREAD_LIMIT)
        .map_err(|_| Failure::Local)?;
    let page = store.browse(None, 0).map_err(|_| Failure::Local)?;
    let root_label = page.as_ref().map(|p| p.folder.clone()).unwrap_or_default();
    Ok(Saved {
        namespace: Some(namespace.to_owned()),
        summary,
        unread,
        page,
        root_label,
    })
}

struct ScanTarget<'a> {
    namespace: &'a str,
    root: &'a str,
    label: &'a str,
}

fn scan(
    dir: &Path,
    target: ScanTarget<'_>,
    source: &mut impl RemoteSource,
    job: &Job,
) -> Result<Outcome, Failure> {
    let mut store = remote_cache::inventory(dir, target.namespace)?;
    store.scan(
        &mut Counted {
            source,
            seen: &job.seen,
        },
        target.root,
        target.label,
        &job.cancel,
    )?;
    let saved = saved_view(&store, target.namespace)?;
    remote_cache::write_setting(dir, "last-source", target.namespace)?;
    Ok(Outcome::Saved(saved))
}

enum Outcome {
    Saved(Saved),
    Certificate {
        fingerprint: Fingerprint,
        changed: bool,
    },
    Forgotten,
    Browsed {
        folder: Option<String>,
        offset: u32,
        page: Option<FolderPage>,
    },
    #[cfg(windows)]
    Devices(Vec<wpd::WpdDevice>),
}

#[derive(Clone, Default)]
struct Job {
    cancel: CancellationToken,
    seen: Arc<AtomicU64>,
}

struct State {
    kind: Kind,
    directory: PathBuf,
    job: Job,
    worker: Option<std::thread::JoinHandle<()>>,
    pending: Option<mpsc::Receiver<Result<Outcome, Failure>>>,
    shown_progress: Option<u64>,
    namespace: Option<String>,
    folder: Option<String>,
    root_label: String,
    offset: u32,
    parent: Option<String>,
    entries: Vec<Entry>,
    #[cfg(windows)]
    devices: Vec<wpd::WpdDevice>,
    dsm: dsm::Session,
    context: Context,
    units: Units,
    timer: Timer,
}

pub(super) struct Dialog {
    window: PortableSourceWindow,
    state: Rc<RefCell<State>>,
}

impl Dialog {
    pub(super) fn new(kind: Kind) -> Result<Self, slint::PlatformError> {
        let window = PortableSourceWindow::new()?;
        window.set_phone(kind == Kind::Phone);
        window.set_dsm(kind == Kind::Dsm);
        let directory = crate::preferences_store::config_path()
            .and_then(|path| path.parent().map(|dir| dir.join(kind.directory())))
            .unwrap_or_default();
        let state = Rc::new(RefCell::new(State {
            kind,
            directory,
            job: Job::default(),
            pending: None,
            worker: None,
            shown_progress: None,
            namespace: None,
            folder: None,
            root_label: String::new(),
            offset: 0,
            parent: None,
            entries: Vec::new(),
            #[cfg(windows)]
            devices: Vec::new(),
            dsm: dsm::Session {
                vault: Arc::new(SystemCredentialVault),
                remembered: Arc::default(),
            },
            context: Context::default(),
            units: Units::default(),
            timer: Timer::default(),
        }));
        let ui = window.as_weak();
        let weak = Rc::downgrade(&state);
        state
            .borrow()
            .timer
            .start(TimerMode::Repeated, Duration::from_millis(150), move || {
                if let (Some(state), Some(window)) = (weak.upgrade(), ui.upgrade()) {
                    state.borrow_mut().poll(&window);
                }
            });
        bind(&window, &state);
        dsm::bind(&window, &state);
        Ok(Self { window, state })
    }

    pub(super) fn close(&self) {
        self.state.borrow().job.cancel.cancel();
        clear_login(&self.window);
        let _ = self.window.hide();
    }

    /// The main event loop has exited. Let pending transactions roll back.
    pub(super) fn finish(&self) {
        self.close();
        if let Some(worker) = self.state.borrow_mut().worker.take() {
            let _ = worker.join();
        }
    }

    pub(super) fn show(
        &self,
        owner: &slint::Window,
        theme: i32,
        context: Context,
        units: Units,
    ) {
        let mut state = self.state.borrow_mut();
        let _scope = context.enter();
        state.context = context;
        state.units = units;
        self.window.global::<WorkshopTheme>().set_mode(theme);
        let vault = (state.kind == Kind::Dsm).then(|| state.dsm.vault.clone());
        let remembered = state.dsm.remembered.clone();
        state.start(&self.window, false, move |dir, _| {
            if let Some(vault) = vault {
                let profile = dsm::load(&*vault);
                if let Ok(mut slot) = remembered.lock() {
                    *slot = profile;
                }
            }
            Ok(Outcome::Saved(read_saved(&dir)?))
        });
        let _ = crate::dialog_placement::show_near(&self.window, owner);
    }
}

fn clear_login(window: &PortableSourceWindow) {
    window.invoke_clear_authority();
    window.invoke_clear_certificate();
    window.set_code("".into());
    window.set_folder("".into());
    window.set_password("".into());
    window.set_username("".into());
    window.set_endpoint("".into());
}

fn bind(window: &PortableSourceWindow, state: &Rc<RefCell<State>>) {
    #[cfg(windows)]
    {
        let ui = window.as_weak();
        let state = state.clone();
        window.on_discover(move || {
            if let Some(window) = ui.upgrade() {
                let mut state = state.borrow_mut();
                if state.pending.is_some() {
                    return;
                }
                state.devices.clear();
                window.set_devices(Default::default());
                window.set_selected_device(-1);
                state.start(&window, false, |_, job| {
                    Ok(Outcome::Devices(wpd::devices_cancellable(&job.cancel)?))
                });
            }
        });
    }
    let ui = window.as_weak();
    let session = state.clone();
    window.on_scan(move || {
        let Some(window) = ui.upgrade() else { return };
        let mut state = session.borrow_mut();
        if state.pending.is_some() {
            return;
        }
        match state.kind {
            Kind::Dsm => dsm::start(&mut state, &window),
            Kind::WebDav => {
                let endpoint = window.get_endpoint().trim().to_owned();
                let certificate = if window.get_private_ca() {
                    let pem = window.get_ca_pem();
                    if window.get_ca_endpoint() != window.get_endpoint()
                        || pem.is_empty()
                        || pem.len()
                            > sortsize_core::storage_connectors::webdav::AUTHORITY_MAX_BYTES
                    {
                        let _scope = state.context.enter();
                        window.set_status(
                            tr!("Check the public CA certificate for this URL.").into(),
                        );
                        window.set_password("".into());
                        return;
                    }
                    Some(pem.as_bytes().to_vec())
                } else {
                    None
                };
                let user = window.get_username().to_string();
                let password = window.get_password().to_string();
                window.set_password("".into());
                state.start(&window, true, move |dir, job| {
                    let mut source = match certificate {
                        Some(ca) => WebDavClient::with_authority(&endpoint, &user, &password, &ca)?,
                        None => WebDavClient::new(&endpoint, &user, &password)?,
                    };
                    drop(password);
                    let root = source.root().to_owned();
                    let namespace = account_key("webdav", &format!("{endpoint}\0{user}"));
                    scan(
                        &dir,
                        ScanTarget {
                            namespace: &namespace,
                            root: &root,
                            label: &endpoint,
                        },
                        &mut source,
                        &job,
                    )
                });
            }
            #[cfg(windows)]
            Kind::Phone => {
                let Some(device) = usize::try_from(window.get_selected_device())
                    .ok()
                    .and_then(|i| state.devices.get(i))
                    .cloned()
                else {
                    return;
                };
                state.start(&window, true, move |dir, job| {
                    let mut source =
                        wpd::WpdSource::open_cancellable(&device.id, job.cancel.clone())?;
                    let namespace = account_key("wpd", &device.id);
                    scan(
                        &dir,
                        ScanTarget {
                            namespace: &namespace,
                            root: wpd::ROOT_FOLDER,
                            label: &device.name,
                        },
                        &mut source,
                        &job,
                    )
                });
            }
            #[cfg(not(windows))]
            Kind::Phone => {}
        }
    });
    let session = state.clone();
    window.on_cancel_scan(move || session.borrow().job.cancel.cancel());
    let ui = window.as_weak();
    let session = state.clone();
    window.on_open_row(move |index| {
        let Some(window) = ui.upgrade() else { return };
        let mut state = session.borrow_mut();
        if let Some(id) = usize::try_from(index)
            .ok()
            .and_then(|i| state.entries.get(i))
            .filter(|e| e.kind == RemoteKind::Directory)
            .map(|e| e.id.clone())
        {
            state.browse(&window, Some(id), 0);
        }
    });
    let ui = window.as_weak();
    let session = state.clone();
    window.on_up_folder(move || {
        if let Some(window) = ui.upgrade() {
            let mut state = session.borrow_mut();
            if let Some(id) = state.parent.clone() {
                state.browse(&window, Some(id), 0);
            }
        }
    });
    for next in [false, true] {
        let ui = window.as_weak();
        let session = state.clone();
        let callback = move || {
            if let Some(window) = ui.upgrade() {
                let mut state = session.borrow_mut();
                let folder = state.folder.clone();
                let offset = if next {
                    state.offset.saturating_add(BROWSE_PAGE)
                } else {
                    state.offset.saturating_sub(BROWSE_PAGE)
                };
                state.browse(&window, folder, offset);
            }
        };
        if next {
            window.on_next_page(callback);
        } else {
            window.on_previous_page(callback);
        }
    }
    let session = state.clone();
    let ui = window.as_weak();
    window.window().on_close_requested(move || {
        session.borrow().job.cancel.cancel();
        if let Some(window) = ui.upgrade() {
            clear_login(&window);
        }
        slint::CloseRequestResponse::HideWindow
    });
}

impl State {
    fn start(
        &mut self,
        window: &PortableSourceWindow,
        scanning: bool,
        operation: impl FnOnce(PathBuf, Job) -> Result<Outcome, Failure> + Send + 'static,
    ) {
        if self.pending.is_some() {
            return;
        }
        let _scope = self.context.enter();
        if !self.directory.is_absolute() {
            window.set_status(Failure::Local.message().into());
            return;
        }
        let directory = self.directory.clone();
        self.job = Job::default();
        let job = self.job.clone();
        let (sender, receiver) = mpsc::channel();
        let Ok(worker) = std::thread::Builder::new()
            .name("source-inventory".into())
            .spawn(move || {
                let _ = sender.send(operation(directory, job));
            })
        else {
            window.set_status(Failure::Local.message().into());
            return;
        };
        self.worker = Some(worker);
        self.pending = Some(receiver);
        self.shown_progress = None;
        window.set_busy(true);
        window.set_scanning(scanning);
        // Browsing offline must not hide what a DSM sign-in still waits for.
        if scanning || self.kind != Kind::Dsm {
            window.set_status("".into());
        }
    }

    fn poll(&mut self, window: &PortableSourceWindow) {
        let Some(receiver) = self.pending.as_ref() else {
            return;
        };
        let _scope = self.context.enter();
        let outcome = match receiver.try_recv() {
            Ok(outcome) => outcome,
            Err(mpsc::TryRecvError::Disconnected) => Err(Failure::Local),
            Err(mpsc::TryRecvError::Empty) => {
                let count = self.job.seen.load(Ordering::Relaxed);
                if window.get_scanning() && self.shown_progress != Some(count) {
                    self.shown_progress = Some(count);
                    window.set_status(tr_format!("Entries received: {}", count).into());
                }
                return;
            }
        };
        self.pending = None;
        window.set_busy(false);
        window.set_scanning(false);
        let browsed = matches!(outcome, Ok(Outcome::Browsed { .. }));
        if self.kind != Kind::Dsm {
            window.set_status("".into());
        } else if !browsed {
            window.set_status("".into());
            dsm::settle(window, &self.dsm, &outcome);
        }
        match outcome {
            Err(error) => window.set_status(error.message().into()),
            Ok(Outcome::Forgotten) => {}
            Ok(Outcome::Certificate {
                fingerprint,
                changed,
            }) => {
                window.set_trust_certificate(false);
                window.set_certificate(fingerprint.to_string().into());
                let notice = ConnectError::Certificate {
                    fingerprint,
                    changed,
                };
                window.set_status(dsm::message(notice).into());
            }
            Ok(Outcome::Saved(saved)) => {
                self.namespace = saved.namespace;
                self.root_label = saved.root_label;
                let measurement = remote_cache::measurement(saved.summary, self.units);
                window.set_measurement(
                    remote_cache::with_unread(measurement, &saved.unread).into(),
                );
                self.apply(window, None, 0, saved.page);
            }
            Ok(Outcome::Browsed {
                folder,
                offset,
                page,
            }) => self.apply(window, folder, offset, page),
            #[cfg(windows)]
            Ok(Outcome::Devices(devices)) => {
                let names: Vec<slint::SharedString> =
                    devices.iter().map(|d| d.name.as_str().into()).collect();
                window.set_devices(slint::ModelRc::new(slint::VecModel::from(names)));
                window.set_selected_device(if devices.is_empty() { -1 } else { 0 });
                if devices.is_empty() {
                    window.set_status(tr!("No portable devices found.").into());
                }
                self.devices = devices;
            }
        }
    }

    fn browse(&mut self, window: &PortableSourceWindow, folder: Option<String>, offset: u32) {
        let Some(ns) = self.namespace.clone() else {
            return;
        };
        self.start(window, false, move |dir, _| {
            let store = remote_cache::inventory(&dir, &ns)?;
            let page = store
                .browse(folder.as_deref(), offset)
                .map_err(|_| Failure::Local)?;
            Ok(Outcome::Browsed {
                folder,
                offset,
                page,
            })
        });
    }

    fn apply(
        &mut self,
        window: &PortableSourceWindow,
        folder: Option<String>,
        offset: u32,
        page: Option<FolderPage>,
    ) {
        self.folder = folder;
        self.offset = offset;
        let (name, parent, entries, next) = page.map_or_else(
            || (String::new(), None, Vec::new(), false),
            |p| (p.folder, p.parent, p.entries, p.next),
        );
        let title = if parent.is_some() {
            format!("{} › {name}", self.root_label)
        } else {
            name
        };
        window.set_folder_name(title.into());
        window.set_has_parent(parent.is_some());
        window.set_has_previous(offset > 0);
        window.set_has_next(next);
        window.set_rows(remote_cache::rows(&entries, self.units));
        self.entries = entries;
        self.parent = parent;
    }
}

#[cfg(test)]
pub(crate) mod tests;
