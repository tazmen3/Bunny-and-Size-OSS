//! Dropbox authorization and read-only inventory work run off the UI thread.
use crate::remote_cache::{Disk, inventory, saved_namespace, valid_namespace, write_setting};
use crate::{DropboxWindow, WorkshopTheme, units::Units};
use slint::{ComponentHandle, Timer, TimerMode};
use sortsize_core::{
    CancellationToken,
    storage_connectors::{
        RemoteError, RemoteKind,
        credentials::{CredentialVault, SystemCredentialVault},
        dropbox::{DropboxAuthorization, DropboxClient, DropboxOAuth, ROOT_FOLDER},
    },
};
use sortsize_store::remote_inventory::{BROWSE_PAGE, FolderPage, ScanError, Summary, account_key};
use std::{
    cell::RefCell,
    fs,
    io::Read,
    path::{Path, PathBuf},
    rc::Rc,
    sync::mpsc::{self, Receiver},
    time::Duration,
};

const CREDENTIAL_ID: &str = "dropbox-desktop-v1";

struct Profile {
    app_key: String,
    namespace: String,
    token: String,
}

impl Profile {
    fn load() -> Result<Option<Self>, Failure> {
        let saved = SystemCredentialVault
            .get(CREDENTIAL_ID)
            .map_err(|_| Failure::Vault)?;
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

    fn save(&self) -> Result<(), Failure> {
        SystemCredentialVault
            .put(
                CREDENTIAL_ID,
                &format!("{}\n{}\n{}", self.app_key, self.namespace, self.token),
            )
            .map_err(|_| Failure::Vault)
    }

    fn client(&mut self) -> Result<DropboxClient, Failure> {
        let tokens = DropboxOAuth::new(&self.app_key)?.refresh(&self.token)?;
        if let Some(rotated) = tokens.refresh_token() {
            self.token = rotated.to_owned();
            self.save()?;
        }
        Ok(DropboxClient::new(tokens.access_token())?)
    }
}

pub(crate) struct Dialog {
    window: DropboxWindow,
    state: Rc<RefCell<State>>,
}

struct State {
    directory: PathBuf,
    pending: Option<DropboxAuthorization>,
    receiver: Option<Receiver<Result<Outcome, Failure>>>,
    cancel: CancellationToken,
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
            pending: None,
            receiver: None,
            cancel: CancellationToken::default(),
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
        state.cancel.cancel();
        state.pending = None;
        self.window.set_authorization_code("".into());
        self.window.set_awaiting_code(false);
        let _ = self.window.hide();
    }

    pub(crate) fn show(&self, theme: i32, context: crate::presentation::Context, units: Units) {
        let mut state = self.state.borrow_mut();
        let _scope = context.enter();
        state.context = context;
        state.units = units;
        self.window.global::<WorkshopTheme>().set_mode(theme);
        if state.receiver.is_none() && state.pending.is_none() {
            state.start(&self.window, false, |directory, _| {
                let profile = Profile::load();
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
        let _ = self.window.show();
    }
}

fn bind(window: &DropboxWindow, state: &Rc<RefCell<State>>) {
    let ui = window.as_weak();
    let session = state.clone();
    window.on_connect(move || {
        if let Some(window) = ui.upgrade() {
            let key = window.get_app_key().trim().to_owned();
            session.borrow_mut().start(&window, false, move |_, _| {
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
            let key = window.get_app_key().trim().to_owned();
            let code = window.get_authorization_code().trim().to_owned();
            window.set_authorization_code("".into());
            window.set_awaiting_code(false);
            if let Some(auth) = state.pending.take() {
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
                    profile.save()?;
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
            session
                .borrow_mut()
                .start(&window, false, move |directory, _| {
                    let mut profile = Profile::load()?.ok_or(RemoteError::Authentication)?;
                    write_setting(&directory, "last-source", &profile.namespace)?;
                    if let Err(error) = profile
                        .client()
                        .and_then(|client| client.revoke().map_err(Into::into))
                        && !matches!(error, Failure::Remote(RemoteError::Authentication))
                    {
                        return Err(error);
                    }
                    SystemCredentialVault
                        .remove(CREDENTIAL_ID)
                        .map_err(|_| Failure::Vault)?;
                    Ok(Outcome::Revoked)
                });
        }
    });
    let ui = window.as_weak();
    let session = state.clone();
    window.on_scan(move || {
        if let Some(window) = ui.upgrade() {
            let location = window.get_folder_path();
            let location = location.trim();
            let root = if location == "/" {
                ROOT_FOLDER
            } else {
                location
            }
            .to_owned();
            let label = if root.is_empty() {
                "Dropbox".to_owned()
            } else {
                root.clone()
            };
            session
                .borrow_mut()
                .start(&window, true, move |directory, cancel| {
                    let mut profile = Profile::load()?.ok_or(RemoteError::Authentication)?;
                    let mut client = profile.client()?;
                    let mut store = inventory(&directory, &profile.namespace)?;
                    write_setting(&directory, "last-source", &profile.namespace)?;
                    store.scan(&mut client, &root, &label, &cancel)?;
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
            state.cancel.cancel();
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
        state.cancel.cancel();
        state.pending = None;
        slint::CloseRequestResponse::HideWindow
    });
}

impl State {
    fn start(
        &mut self,
        window: &DropboxWindow,
        scanning: bool,
        job: impl FnOnce(PathBuf, CancellationToken) -> Result<Outcome, Failure> + Send + 'static,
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
        self.cancel = CancellationToken::default();
        let cancel = self.cancel.clone();
        let (sender, receiver) = mpsc::channel();
        if std::thread::Builder::new()
            .name("dropbox-source".into())
            .spawn(move || {
                let _ = sender.send(job(directory, cancel));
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
            Err(mpsc::TryRecvError::Empty) => return,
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
                if !self.cancel.is_cancelled() {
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
        window.set_measurement(crate::remote_cache::measurement(view.summary, self.units).into());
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

fn view(directory: &Path, namespace: Option<String>) -> Result<View, Failure> {
    let Some(ref id) = namespace else {
        return Ok(View {
            namespace,
            summary: None,
            page: None,
        });
    };
    let store = inventory(directory, id)?;
    let summary = store
        .summary()
        .map_err(|_| Failure::Disk)?
        .map(|(_, summary)| summary);
    let page = store.browse(None, 0).map_err(|_| Failure::Disk)?;
    Ok(View {
        namespace,
        summary,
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
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Ok(option_env!("BUNNY_DROPBOX_APP_KEY")
                .unwrap_or_default()
                .into())
        }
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
