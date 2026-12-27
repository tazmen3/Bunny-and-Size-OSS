//! Synology DSM sign-in for the shared source window.
use super::{Failure, Job, Outcome, ScanTarget, State, scan};
use crate::PortableSourceWindow;
use serde::{Deserialize, Serialize};
use slint::ComponentHandle;
use sortsize_core::storage_connectors::{
    credentials::CredentialVault,
    dsm::{ALL_SHARES, ConnectError, DsmClient, Endpoint, Fingerprint, Login, folder_path},
};
use sortsize_store::remote_inventory::account_key;
use std::{
    cell::RefCell,
    path::Path,
    rc::Rc,
    sync::{Arc, Mutex},
};

const CREDENTIAL_ID: &str = "dsm-desktop-v1";

/// Remembered connection. The whole record lives in the system vault.
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Profile {
    endpoint: String,
    user: String,
    folder: String,
    certificate: Option<String>,
    password: String,
    device: Option<String>,
}

/// Shared with the worker, which saves the connection before a long scan.
pub(super) type Remembered = Arc<Mutex<Option<Profile>>>;

pub(super) struct Session {
    pub(super) vault: Arc<dyn CredentialVault>,
    pub(super) remembered: Remembered,
}

pub(super) fn load(vault: &dyn CredentialVault) -> Option<Profile> {
    // Without a vault the window still opens: the user can type everything.
    let secret = vault.get(CREDENTIAL_ID).ok()??;
    serde_json::from_str(secret.expose()).ok()
}

fn save(vault: &dyn CredentialVault, profile: &Profile) -> Result<(), Failure> {
    let text = serde_json::to_string(profile).map_err(|_| Failure::Vault)?;
    vault.put(CREDENTIAL_ID, &text).map_err(|_| Failure::Vault)
}

fn show(window: &PortableSourceWindow, session: &Session) {
    let remembered = session.remembered.lock().ok().and_then(|p| p.clone());
    window.set_remember(remembered.is_some());
    window.set_saved_password(remembered.is_some());
    if let Some(profile) = remembered
        && window.get_endpoint().is_empty()
    {
        window.set_endpoint(profile.endpoint.into());
        window.set_username(profile.user.into());
        window.set_folder(profile.folder.trim_matches('/').into());
    }
}

struct Request {
    endpoint: Endpoint,
    user: String,
    password: String,
    folder: String,
    code: Option<String>,
    device: Option<String>,
    certificate: Option<Fingerprint>,
    remember: bool,
}

fn request(window: &PortableSourceWindow, session: &Session) -> Result<Request, Failure> {
    let endpoint = Endpoint::parse(&window.get_endpoint())?;
    let folder = folder_path(&window.get_folder())?;
    let user = window.get_username().trim().to_owned();
    // A remembered secret only ever goes back to its own server and account.
    let remembered = session
        .remembered
        .lock()
        .ok()
        .and_then(|p| p.clone())
        .filter(|p| p.endpoint == endpoint.as_str() && p.user == user);
    let mut password = window.get_password().to_string();
    if password.is_empty()
        && let Some(profile) = &remembered
    {
        password.clone_from(&profile.password);
    }
    if user.is_empty() || password.is_empty() {
        return Err(ConnectError::Credentials.into());
    }
    let certificate = if window.get_trust_certificate() {
        Fingerprint::parse(&window.get_certificate())
    } else {
        remembered
            .as_ref()
            .and_then(|p| p.certificate.as_deref())
            .and_then(Fingerprint::parse)
    };
    let code = window.get_code().replace(' ', "");
    Ok(Request {
        endpoint,
        user,
        password,
        folder,
        code: (!code.is_empty()).then_some(code),
        device: remembered.and_then(|p| p.device),
        certificate,
        remember: window.get_remember(),
    })
}

fn run(
    dir: &Path,
    request: &Request,
    vault: &dyn CredentialVault,
    remembered: &Remembered,
    job: &Job,
) -> Result<Outcome, Failure> {
    let login = Login {
        user: &request.user,
        password: &request.password,
        code: request.code.as_deref(),
        device: request.device.as_deref(),
        remember_device: request.remember,
        certificate: request.certificate,
    };
    let mut source = match DsmClient::connect(&request.endpoint, &login) {
        Ok(source) => source,
        Err(ConnectError::Certificate {
            fingerprint,
            changed,
        }) => {
            return Ok(Outcome::Certificate {
                fingerprint,
                changed,
            });
        }
        Err(error) => return Err(error.into()),
    };
    if request.remember {
        let profile = Profile {
            endpoint: request.endpoint.as_str().to_owned(),
            user: request.user.clone(),
            folder: request.folder.clone(),
            certificate: request.certificate.map(|c| c.to_string()),
            password: request.password.clone(),
            device: source
                .device()
                .map(|device| device.expose().to_owned())
                .or_else(|| request.device.clone()),
        };
        save(vault, &profile)?;
        if let Ok(mut slot) = remembered.lock() {
            *slot = Some(profile);
        }
    }
    let endpoint = request.endpoint.as_str();
    let namespace = account_key(
        "dsm",
        &format!("{endpoint}\0{}\0{}", request.user, request.folder),
    );
    let label = if request.folder == ALL_SHARES {
        endpoint.to_owned()
    } else {
        format!("{endpoint}{}", request.folder)
    };
    scan(
        dir,
        ScanTarget {
            namespace: &namespace,
            root: &request.folder,
            label: &label,
        },
        &mut source,
        job,
    )
}

pub(super) fn start(state: &mut State, window: &PortableSourceWindow) {
    let request = match request(window, &state.dsm) {
        Ok(request) => request,
        Err(error) => {
            let _scope = state.context.enter();
            window.set_status(error.message().into());
            return;
        }
    };
    window.set_code("".into());
    let vault = state.dsm.vault.clone();
    let remembered = state.dsm.remembered.clone();
    // The masked password stays in its field until the outcome is known: a
    // certificate or a one-time code may still have to be confirmed.
    state.start(window, true, move |dir, job| {
        run(&dir, &request, &*vault, &remembered, &job)
    });
}

/// The typed password is only kept for an immediate confirmation step.
pub(super) fn settle(
    window: &PortableSourceWindow,
    session: &Session,
    outcome: &Result<Outcome, Failure>,
) {
    // A pending confirmation must not undo the choice to remember.
    if matches!(outcome, Ok(Outcome::Saved(_) | Outcome::Forgotten)) {
        show(window, session);
    }
    let confirm = matches!(
        outcome,
        Ok(Outcome::Certificate { .. })
            | Err(Failure::Connect(
                ConnectError::CodeRequired | ConnectError::CodeRejected
            ))
    );
    if !confirm {
        window.set_password("".into());
    }
}

pub(super) fn bind(window: &PortableSourceWindow, state: &Rc<RefCell<State>>) {
    let ui = window.as_weak();
    let state = state.clone();
    window.on_forget_connection(move || {
        let Some(window) = ui.upgrade() else { return };
        let mut state = state.borrow_mut();
        let vault = state.dsm.vault.clone();
        let remembered = state.dsm.remembered.clone();
        state.start(&window, false, move |_, _| {
            vault.remove(CREDENTIAL_ID).map_err(|_| Failure::Vault)?;
            if let Ok(mut slot) = remembered.lock() {
                *slot = None;
            }
            Ok(Outcome::Forgotten)
        });
    });
}

pub(super) fn message(error: ConnectError) -> &'static str {
    match error {
        ConnectError::Source(error) => Failure::Source(error).message(),
        ConnectError::Address => tr!("Invalid source address or metadata."),
        ConnectError::HttpsRequired => {
            tr!("Use the HTTPS address of DSM, for example https://nas:5001.")
        }
        ConnectError::Certificate { changed: false, .. } => {
            tr!("Compare this fingerprint with the certificate shown in DSM, then confirm it.")
        }
        ConnectError::Certificate { changed: true, .. } => {
            tr!("The NAS certificate has changed. Confirm it only if you expected this change.")
        }
        ConnectError::Credentials => tr!("Authentication failed. Check your credentials."),
        ConnectError::AccountDisabled => tr!("This DSM account is disabled."),
        ConnectError::PermissionDenied => {
            tr!("This account is not allowed to use File Station.")
        }
        ConnectError::CodeRequired => tr!("Enter the one-time code of this account."),
        ConnectError::CodeRejected => tr!("The one-time code was rejected."),
        ConnectError::CodeSetupRequired => {
            tr!("DSM requires two-factor sign-in. Set it up in DSM for this account first.")
        }
        ConnectError::AddressBlocked => {
            tr!("DSM has blocked this computer after several failed sign-ins.")
        }
        ConnectError::PasswordExpired => tr!("The password has expired. Change it in DSM."),
        ConnectError::Unsupported => {
            tr!("This NAS does not offer the required File Station services.")
        }
    }
}
