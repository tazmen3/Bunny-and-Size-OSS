//! Dropbox authorization and read-only inventory work run off the UI thread.
use crate::remote_cache::{
    Counted, Disk, UNREAD_LIMIT, inventory, saved_namespace, valid_namespace, with_unread,
    write_setting,
};
use crate::{DropboxWindow, WorkshopTheme, units::Units};
use slint::{ComponentHandle, Timer, TimerMode};
use sortsize_core::{
    CancellationToken,
    storage_connectors::{
        RemoteError, RemoteKind,
        credentials::{CredentialVault, SystemCredentialVault},
        dropbox::{DropboxAuthorization, DropboxClient, DropboxOAuth, DropboxSession, folder_path},
    },
};
use sortsize_store::remote_inventory::{BROWSE_PAGE, FolderPage, ScanError, Summary, account_key};
use std::{
    cell::RefCell,
    fs,
    io::Read,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver},
    },
    time::Duration,
};

const CREDENTIAL_ID: &str = "dropbox-desktop-v1";

/// Public identifier of the Bunny and Size application at Dropbox (ADR 0106).
/// PKCE uses no app secret: never put one here. If it is emptied, the window
/// asks for a key. `BUNNY_DROPBOX_APP_KEY` replaces it at build time.
const BUILT_IN_KEY: &str = match option_env!("BUNNY_DROPBOX_APP_KEY") {
    Some(key) => key,
    None => "s3p1va8jfqwf20u",
};

struct Profile {
    app_key: String,
    namespace: String,
    token: String,
}

impl Profile {
    fn load(vault: &dyn CredentialVault) -> Result<Option<Self>, Failure> {
        let saved = vault.get(CREDENTIAL_ID).map_err(|_| Failure::Vault)?;
        let Some(saved) = saved else { return Ok(None) };
        let mut parts = saved.expose().splitn(3, '\n');
        let Some((app_key, namespace, token)) = parts
            .next()
            .zip(parts.next())
            .zip(parts.next())
            .map(|((key, namespace), token)| (key, namespace, token))
        else {
            return Err(Failure::Vault);
        };
        if !valid_namespace(namespace) || app_key.is_empty() || token.is_empty() {
            return Err(Failure::Vault);
        }
        Ok(Some(Self {
            app_key: app_key.to_owned(),
            namespace: namespace.to_owned(),
            token: token.to_owned(),
        }))
    }

    fn save(&self, vault: &dyn CredentialVault) -> Result<(), Failure> {
        vault
            .put(
                CREDENTIAL_ID,
                &format!("{}\n{}\n{}", self.app_key, self.namespace, self.token),
            )
            .map_err(|_| Failure::Vault)
    }

    fn client(&mut self, vault: &dyn CredentialVault) -> Result<DropboxClient, Failure> {
        let tokens = DropboxOAuth::new(&self.app_key)?.refresh(&self.token)?;
        if let Some(rotated) = tokens.refresh_token() {
            self.token = rotated.to_owned();
            self.save(vault)?;
        }
        Ok(DropboxClient::new(tokens.access_token())?)
    }
}

/// What the worker shares with the window during a job.
#[derive(Clone, Default)]
struct Job {
    cancel: CancellationToken,
    seen: Arc<AtomicU64>,
    waiting: Arc<AtomicBool>,
}

pub(crate) struct Dialog {
    window: DropboxWindow,
    state: Rc<RefCell<State>>,
}

struct State {
    directory: PathBuf,
    built_in_key: &'static str,
    vault: Arc<dyn CredentialVault>,
    pending: Option<DropboxAuthorization>,
    receiver: Option<Receiver<Result<Outcome, Failure>>>,
    job: Job,
    folder: Option<String>,
    offset: u32,
    parent: Option<String>,
    namespace: Option<String>,
    rows: Vec<sortsize_store::remote_inventory::Entry>,
    units: Units,
    context: crate::presentation::Context,
    timer: Timer,
}

enum Outcome {
    Loaded {
        app_key: String,
        connected: Result<bool, Failure>,
        view: View,
    },
    Browser(DropboxAuthorization),
    Authorized(View),
    Revoked,
    Forgotten,
    Scanned(View),
    Browsed {
        folder: Option<String>,
        offset: u32,
        page: Option<FolderPage>,
    },
}

struct View {
    namespace: Option<String>,
    summary: Option<Summary>,
    unread: Vec<String>,
    page: Option<FolderPage>,
}

enum Failure {
    Remote(RemoteError),
    Vault,
    Disk,
    Browser,
}

impl From<Disk> for Failure {
    fn from(_: Disk) -> Self {
        Self::Disk
    }
}

impl From<RemoteError> for Failure {
    fn from(error: RemoteError) -> Self {
        Self::Remote(error)
    }
}

impl From<ScanError> for Failure {
    fn from(error: ScanError) -> Self {
        match error {
            ScanError::Store(_) => Self::Disk,
            ScanError::Source(error) => Self::Remote(error),
        }
    }
}

impl Failure {
    fn message(&self) -> &'static str {
        match self {
            Self::Remote(RemoteError::AccessDenied) => tr!("Dropbox denied access to this folder."),
            Self::Remote(RemoteError::NotFound) => tr!("Dropbox could not find this folder."),
            Self::Remote(RemoteError::Authentication) => {
                tr!("Dropbox authorization expired or failed. Reconnect and try again.")
            }
            Self::Remote(RemoteError::RateLimited { .. }) => {
                tr!("Dropbox is limiting requests. Try again later.")
            }
            Self::Remote(RemoteError::Unavailable) => {
                tr!("Dropbox is unavailable. Check your connection.")
            }
            Self::Remote(RemoteError::InvalidResponse) => {
                tr!("Dropbox data or connection settings are invalid.")
            }
            Self::Remote(RemoteError::Cancelled) => {
                tr!("Scan cancelled. Your previous inventory is available.")
            }
            Self::Vault => tr!("The system credential store is unavailable or locked."),
            Self::Disk => tr!("The local Dropbox inventory could not be read or saved."),
            Self::Browser => tr!("The browser could not be opened."),
        }
    }
}

impl Dialog {
    pub(crate) fn new() -> Result<Self, slint::PlatformError> {
        let window = DropboxWindow::new()?;
        let directory = crate::preferences_store::config_path()
            .and_then(|path| path.parent().map(|dir| dir.join("dropbox")))
            .unwrap_or_default();
        let state = Rc::new(RefCell::new(State {
            directory,
            built_in_key: BUILT_IN_KEY,
            vault: Arc::new(SystemCredentialVault),
            pending: None,
            receiver: None,
            job: Job::default(),
            folder: None,
            offset: 0,
            parent: None,
            namespace: None,
            rows: Vec::new(),
            units: Units::default(),
            context: crate::presentation::Context::default(),
            timer: Timer::default(),
        }));
        let weak = Rc::downgrade(&state);
        let ui = window.as_weak();
        state
            .borrow()
            .timer
            .start(TimerMode::Repeated, Duration::from_millis(70), move || {
                if let (Some(state), Some(window)) = (weak.upgrade(), ui.upgrade()) {
                    state.borrow_mut().poll(&window);
                }
            });
        bind(&window, &state);
        Ok(Self { window, state })
    }

    pub(crate) fn close(&self) {
        let mut state = self.state.borrow_mut();
        state.job.cancel.cancel();
        state.pending = None;
        self.window.set_authorization_code("".into());
        self.window.set_awaiting_code(false);
        let _ = self.window.hide();
    }

    pub(crate) fn show(
        &self,
        owner: &slint::Window,
        theme: i32,
        context: crate::presentation::Context,
        units: Units,
    ) {
        let mut state = self.state.borrow_mut();
        let _scope = context.enter();
        state.context = context;
        state.units = units;
        self.window.global::<WorkshopTheme>().set_mode(theme);
        self.window.set_built_in_key(!state.built_in_key.is_empty());
        if state.receiver.is_none() && state.pending.is_none() {
            let vault = state.vault.clone();
            state.start(&self.window, false, move |directory, _| {
                let profile = Profile::load(&*vault);
                let (app_key, namespace) = match &profile {
                    Ok(Some(profile)) => (profile.app_key.clone(), Some(profile.namespace.clone())),
                    _ => (saved_key(&directory)?, saved_namespace(&directory)?),
                };
                Ok(Outcome::Loaded {
                    app_key,
                    connected: profile.map(|profile| profile.is_some()),
                    view: view(&directory, namespace)?,
                })
            });
        }
        let _ = crate::dialog_placement::show_near(&self.window, owner);
    }
}

fn bind(window: &DropboxWindow, state: &Rc<RefCell<State>>) {
    let ui = window.as_weak();
    let session = state.clone();
    window.on_connect(move || {
        if let Some(window) = ui.upgrade() {
            let mut state = session.borrow_mut();
            let key = state.connection_key(&window);
            state.start(&window, false, move |_, _| {
                let auth = DropboxOAuth::new(&key)?.begin()?;
                open_browser(auth.url())?;
                Ok(Outcome::Browser(auth))
            });
        }
    });
    let ui = window.as_weak();
    let session = state.clone();
    window.on_authorize(move || {
        if let Some(window) = ui.upgrade() {
            let mut state = session.borrow_mut();
            let key = state.connection_key(&window);
            let code = window.get_authorization_code().trim().to_owned();
            window.set_authorization_code("".into());
            window.set_awaiting_code(false);
            if let Some(auth) = state.pending.take() {
                let vault = state.vault.clone();
                state.start(&window, false, move |directory, _| {
                    let tokens = DropboxOAuth::new(&key)?.exchange(auth, &code)?;
                    let refresh = tokens.refresh_token().ok_or(RemoteError::InvalidResponse)?;
                    let account = tokens.account_id().ok_or(RemoteError::InvalidResponse)?;
                    let namespace = account_key("dropbox", account);
                    let profile = Profile {
                        app_key: key,
                        namespace: namespace.clone(),
                        token: refresh.to_owned(),
                    };
                    profile.save(&*vault)?;
                    write_setting(&directory, "app-key", &profile.app_key)?;
                    write_setting(&directory, "last-source", &namespace)?;
                    Ok(Outcome::Authorized(view(&directory, Some(namespace))?))
                });
            }
        }
    });
    let ui = window.as_weak();
    let session = state.clone();
    window.on_revoke(move || {
        if let Some(window) = ui.upgrade() {
            let mut state = session.borrow_mut();
            let vault = state.vault.clone();
            state.start(&window, false, move |directory, _| {
                let mut profile = Profile::load(&*vault)?.ok_or(RemoteError::Authentication)?;
                write_setting(&directory, "last-source", &profile.namespace)?;
                if let Err(error) = profile
                    .client(&*vault)
                    .and_then(|client| client.revoke().map_err(Into::into))
                    && !matches!(error, Failure::Remote(RemoteError::Authentication))
                {
                    return Err(error);
                }
                vault.remove(CREDENTIAL_ID).map_err(|_| Failure::Vault)?;
                Ok(Outcome::Revoked)
            });
        }
    });
    let ui = window.as_weak();
    let session = state.clone();
    window.on_forget(move || {
        if let Some(window) = ui.upgrade() {
            let mut state = session.borrow_mut();
            let vault = state.vault.clone();
            state.start(&window, false, move |directory, _| {
                // The saved inventory stays readable without the secret.
                if let Ok(Some(profile)) = Profile::load(&*vault) {
                    write_setting(&directory, "last-source", &profile.namespace)?;
                }
                vault.remove(CREDENTIAL_ID).map_err(|_| Failure::Vault)?;
                Ok(Outcome::Forgotten)
            });
        }
    });
    let ui = window.as_weak();
    let session = state.clone();
    window.on_scan(move || {
        if let Some(window) = ui.upgrade() {
            let root = folder_path(&window.get_folder_path());
            let label = if root.is_empty() {
                "Dropbox".to_owned()
            } else {
                root.clone()
            };
            let mut state = session.borrow_mut();
            let vault = state.vault.clone();
            state.start(&window, true, move |directory, job| {
                let mut profile = Profile::load(&*vault)?.ok_or(RemoteError::Authentication)?;
                let mut source = DropboxSession::open(
                    DropboxOAuth::new(&profile.app_key)?,
                    &profile.token,
                    job.cancel.clone(),
                    job.waiting.clone(),
                )?;
                let mut store = inventory(&directory, &profile.namespace)?;
                write_setting(&directory, "last-source", &profile.namespace)?;
                let scanned = store.scan(
                    &mut Counted {
                        source: &mut source,
                        seen: &job.seen,
                    },
                    &root,
                    &label,
                    &job.cancel,
                );
                // A replaced credential must survive a failed scan too.
                if let Some(token) = source.rotated_refresh_token() {
                    profile.token = token.to_owned();
                    profile.save(&*vault)?;
                }
                scanned?;
                Ok(Outcome::Scanned(view(&directory, Some(profile.namespace))?))
            });
        }
    });
    let ui = window.as_weak();
    let session = state.clone();
    window.on_cancel_scan(move || {
        let mut state = session.borrow_mut();
        if let Some(window) = ui.upgrade()
            && window.get_awaiting_code()
        {
            state.pending = None;
            window.set_awaiting_code(false);
            window.set_authorization_code("".into());
            window.set_status("".into());
        } else {
            state.job.cancel.cancel();
        }
    });
    let ui = window.as_weak();
    let session = state.clone();
    window.on_open_row(move |index| {
        if let Some(window) = ui.upgrade() {
            let mut state = session.borrow_mut();
            if let Some(row) = state.rows.get(index as usize)
                && row.kind == RemoteKind::Directory
            {
                let folder = row.id.clone();
                state.browse(&window, Some(folder), 0);
            }
        }
    });
    let ui = window.as_weak();
    let session = state.clone();
    window.on_up_folder(move || {
        if let Some(window) = ui.upgrade() {
            let mut state = session.borrow_mut();
            let parent = state.parent.clone();
            state.browse(&window, parent, 0);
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
    window.window().on_close_requested(move || {
        let mut state = session.borrow_mut();
        state.job.cancel.cancel();
        state.pending = None;
        slint::CloseRequestResponse::HideWindow
    });
}

impl State {
    /// Key of a new connection. An existing one keeps the key it was made with.
    fn connection_key(&self, window: &DropboxWindow) -> String {
        if self.built_in_key.is_empty() {
            window.get_app_key().trim().to_owned()
        } else {
            self.built_in_key.to_owned()
        }
    }

    fn start(
        &mut self,
        window: &DropboxWindow,
        scanning: bool,
        operation: impl FnOnce(PathBuf, Job) -> Result<Outcome, Failure> + Send + 'static,
    ) {
        if self.receiver.is_some() {
            return;
        }
        let _scope = self.context.enter();
        if !self.directory.is_absolute() {
            window.set_status(Failure::Disk.message().into());
            return;
        }
        let directory = self.directory.clone();
        self.job = Job::default();
        let job = self.job.clone();
        let (sender, receiver) = mpsc::channel();
        if std::thread::Builder::new()
            .name("dropbox-source".into())
            .spawn(move || {
                let _ = sender.send(operation(directory, job));
            })
            .is_err()
        {
            window.set_status(Failure::Disk.message().into());
            return;
        }
        self.receiver = Some(receiver);
        window.set_busy(true);
        window.set_scanning(scanning);
        window.set_status(if scanning {
            tr!("Scanning Dropbox metadata…").into()
        } else {
            "".into()
        });
    }

    fn poll(&mut self, window: &DropboxWindow) {
        let Some(receiver) = &self.receiver else {
            return;
        };
        let outcome = match receiver.try_recv() {
            Ok(outcome) => outcome,
            Err(mpsc::TryRecvError::Empty) => {
                if window.get_scanning() {
                    let _scope = self.context.enter();
                    let status = progress(&self.job);
                    if window.get_status() != status {
                        window.set_status(status.into());
                    }
                }
                return;
            }
            Err(mpsc::TryRecvError::Disconnected) => Err(Failure::Disk),
        };
        let _scope = self.context.enter();
        self.receiver = None;
        window.set_busy(false);
        window.set_scanning(false);
        match outcome {
            Ok(Outcome::Loaded {
                app_key,
                connected,
                view,
            }) => {
                window.set_awaiting_code(false);
                window.set_authorization_code("".into());
                window.set_app_key(app_key.into());
                window.set_connected(connected.as_ref().is_ok_and(|value| *value));
                if let Err(error) = connected {
                    window.set_status(error.message().into());
                }
                self.apply_view(window, view);
            }
            Ok(Outcome::Browser(auth)) => {
                if !self.job.cancel.is_cancelled() {
                    self.pending = Some(auth);
                    window.set_awaiting_code(true);
                }
            }
            Ok(Outcome::Authorized(view)) => {
                window.set_connected(true);
                self.apply_view(window, view);
                window.set_status(tr!("Dropbox is connected.").into());
            }
            Ok(Outcome::Revoked) => {
                window.set_connected(false);
                window.set_status(tr!("Dropbox access was revoked.").into());
            }
            Ok(Outcome::Forgotten) => {
                window.set_connected(false);
                window.set_status(
                    tr!("Connection forgotten on this computer. To withdraw the access too, revoke it in your Dropbox account.").into(),
                );
            }
            Ok(Outcome::Scanned(view)) => {
                self.apply_view(window, view);
                window.set_status(tr!("Dropbox inventory saved on this computer.").into());
            }
            Ok(Outcome::Browsed {
                folder,
                offset,
                page,
            }) => {
                self.folder = folder;
                self.offset = offset;
                self.apply_page(window, page);
            }
            Err(error) => {
                if matches!(error, Failure::Remote(RemoteError::Authentication)) {
                    window.set_connected(false);
                }
                window.set_status(error.message().into());
            }
        }
    }

    fn browse(&mut self, window: &DropboxWindow, folder: Option<String>, offset: u32) {
        let Some(namespace) = self.namespace.clone() else {
            return;
        };
        self.start(window, false, move |directory, _| {
            let page = inventory(&directory, &namespace)?
                .browse(folder.as_deref(), offset)
                .map_err(|_| Failure::Disk)?;
            Ok(Outcome::Browsed {
                folder,
                offset,
                page,
            })
        });
    }

    fn apply_view(&mut self, window: &DropboxWindow, view: View) {
        self.namespace = view.namespace;
        let measurement = crate::remote_cache::measurement(view.summary, self.units);
        window.set_measurement(with_unread(measurement, &view.unread).into());
        self.folder = None;
        self.offset = 0;
        self.apply_page(window, view.page);
    }

    fn apply_page(&mut self, window: &DropboxWindow, page: Option<FolderPage>) {
        let (name, parent, rows, next) = page.map_or_else(
            || (String::new(), None, Vec::new(), false),
            |page| (page.folder, page.parent, page.entries, page.next),
        );
        window.set_folder_name(name.into());
        window.set_has_parent(parent.is_some());
        window.set_has_next(next);
        window.set_has_previous(self.offset != 0);
        window.set_rows(crate::remote_cache::rows(&rows, self.units));
        self.parent = parent;
        self.rows = rows;
    }
}

fn progress(job: &Job) -> String {
    if job.waiting.load(Ordering::Relaxed) {
        return tr!("Dropbox asked to wait. The scan will resume by itself.").to_owned();
    }
    match job.seen.load(Ordering::Relaxed) {
        0 => tr!("Scanning Dropbox metadata…").to_owned(),
        count => tr_format!("Entries received: {}", count),
    }
}

fn view(directory: &Path, namespace: Option<String>) -> Result<View, Failure> {
    let Some(ref id) = namespace else {
        return Ok(View {
            namespace,
            summary: None,
            unread: Vec::new(),
            page: None,
        });
    };
    let store = inventory(directory, id)?;
    let summary = store
        .summary()
        .map_err(|_| Failure::Disk)?
        .map(|(_, summary)| summary);
    let unread = store.unread(UNREAD_LIMIT).map_err(|_| Failure::Disk)?;
    let page = store.browse(None, 0).map_err(|_| Failure::Disk)?;
    Ok(View {
        namespace,
        summary,
        unread,
        page,
    })
}

fn saved_key(directory: &Path) -> Result<String, Failure> {
    match fs::File::open(directory.join("app-key")) {
        Ok(file) => {
            let mut key = String::new();
            file.take(257)
                .read_to_string(&mut key)
                .map_err(|_| Failure::Disk)?;
            if key.len() > 256 {
                return Err(Failure::Disk);
            }
            Ok(key)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(_) => Err(Failure::Disk),
    }
}

#[cfg(target_os = "linux")]
fn open_browser(url: &str) -> Result<(), Failure> {
    let mut browser = std::process::Command::new("xdg-open")
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|_| Failure::Browser)?;
    std::thread::spawn(move || {
        let _ = browser.wait();
    });
    Ok(())
}

#[cfg(windows)]
fn open_browser(url: &str) -> Result<(), Failure> {
    use windows::{
        Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL},
        core::{PCWSTR, w},
    };
    let url = url.encode_utf16().chain([0]).collect::<Vec<_>>();
    let result = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(url.as_ptr()),
            None,
            None,
            SW_SHOWNORMAL,
        )
    };
    ((result.0 as isize) > 32)
        .then_some(())
        .ok_or(Failure::Browser)
}

#[cfg(test)]
mod tests;
