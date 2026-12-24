use std::time::{Duration, Instant};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use ureq::http::StatusCode;

use super::{
    ERROR_BODY_BYTES, RemoteError, Transport, check_status, read_json, transport_error,
    valid_secret,
};

const AUTHORIZE_URL: &str = "https://www.dropbox.com/oauth2/authorize";
const TOKEN_PATH: &str = "/oauth2/token";
const SCOPES: &str = "files.metadata.read";
const CONSENT_VALIDITY: Duration = Duration::from_secs(15 * 60);

/// OAuth client for an installed application using a public Dropbox app key.
pub struct DropboxOAuth {
    app_key: String,
    transport: Transport,
}

/// Single-use authorization. Its verifier is deliberately private and never formatted.
pub struct DropboxAuthorization {
    app_key: String,
    url: String,
    verifier: String,
    created: Instant,
}

impl DropboxAuthorization {
    /// Open this URL in the system browser to request metadata access.
    pub fn url(&self) -> &str {
        &self.url
    }
}

/// Short-lived bearer access and, on the initial grant, a renewable credential.
pub struct DropboxTokens {
    access_token: String,
    refresh_token: Option<String>,
    account_id: Option<String>,
    expires_in: u64,
}

impl DropboxTokens {
    pub fn access_token(&self) -> &str {
        &self.access_token
    }

    pub fn refresh_token(&self) -> Option<&str> {
        self.refresh_token.as_deref()
    }

    pub fn account_id(&self) -> Option<&str> {
        self.account_id.as_deref()
    }

    pub fn expires_in(&self) -> u64 {
        self.expires_in
    }
}

impl DropboxOAuth {
    pub fn new(app_key: &str) -> Result<Self, RemoteError> {
        Self::with_transport(app_key, Transport::new())
    }

    pub(super) fn with_transport(app_key: &str, transport: Transport) -> Result<Self, RemoteError> {
        if app_key.is_empty()
            || app_key.len() > 128
            || !app_key
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        {
            return Err(RemoteError::Authentication);
        }

        Ok(Self {
            app_key: app_key.to_owned(),
            transport,
        })
    }

    /// Start explicit consent. Dropbox displays a short-lived code for the user to copy.
    pub fn begin(&self) -> Result<DropboxAuthorization, RemoteError> {
        let mut randomness = [0; 32];
        getrandom::fill(&mut randomness).map_err(|_| RemoteError::Unavailable)?;
        let verifier = URL_SAFE_NO_PAD.encode(randomness);
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let url = format!(
            "{AUTHORIZE_URL}?client_id={}&response_type=code&token_access_type=offline&scope={SCOPES}&code_challenge_method=S256&code_challenge={challenge}",
            self.app_key
        );

        Ok(DropboxAuthorization {
            app_key: self.app_key.clone(),
            url,
            verifier,
            created: Instant::now(),
        })
    }

    /// Exchange the code shown by Dropbox. The verifier is consumed by this attempt.
    pub fn exchange(
        &self,
        authorization: DropboxAuthorization,
        code: &str,
    ) -> Result<DropboxTokens, RemoteError> {
        let code = code.trim();
        if self.app_key != authorization.app_key
            || authorization.created.elapsed() >= CONSENT_VALIDITY
            || !valid_secret(code)
        {
            return Err(RemoteError::Authentication);
        }

        let tokens = self.grant([
            ("grant_type", "authorization_code"),
            ("client_id", self.app_key.as_str()),
            ("code", code),
            ("code_verifier", authorization.verifier.as_str()),
        ])?;
        if tokens.refresh_token.is_none() || tokens.account_id.is_none() {
            return Err(RemoteError::InvalidResponse);
        }
        Ok(tokens)
    }

    /// Use the refresh token stored by the operating system to obtain short-lived access.
    pub fn refresh(&self, refresh_token: &str) -> Result<DropboxTokens, RemoteError> {
        if !valid_secret(refresh_token) {
            return Err(RemoteError::Authentication);
        }
        self.grant([
            ("grant_type", "refresh_token"),
            ("client_id", self.app_key.as_str()),
            ("refresh_token", refresh_token),
        ])
    }

    fn grant<const N: usize>(
        &self,
        parameters: [(&str, &str); N],
    ) -> Result<DropboxTokens, RemoteError> {
        let response = self
            .transport
            .agent
            .post(self.transport.endpoint(TOKEN_PATH))
            .send_form(parameters)
            .map_err(transport_error)?;
        if response.status() == StatusCode::BAD_REQUEST {
            return Err(RemoteError::Authentication);
        }
        let response: TokenResponse = read_json(check_status(response)?, ERROR_BODY_BYTES)?;
        response.into_tokens()
    }
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    refresh_token: Option<String>,
    account_id: Option<String>,
    expires_in: u64,
    token_type: String,
}

impl TokenResponse {
    fn into_tokens(self) -> Result<DropboxTokens, RemoteError> {
        if !self.token_type.eq_ignore_ascii_case("bearer")
            || self.expires_in == 0
            || !valid_secret(&self.access_token)
            || self
                .refresh_token
                .as_deref()
                .is_some_and(|token| !valid_secret(token))
            || self
                .account_id
                .as_deref()
                .is_some_and(|id| !valid_secret(id))
        {
            return Err(RemoteError::InvalidResponse);
        }

        Ok(DropboxTokens {
            access_token: self.access_token,
            refresh_token: self.refresh_token,
            account_id: self.account_id,
            expires_in: self.expires_in,
        })
    }
}
