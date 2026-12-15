//! Browser-native OIDC/PKCE account session for `wasm32` targets.
//!
//! Replaces the desktop loopback `TcpListener` with standard browser redirect
//! PKCE while preserving the exact `AccountService` public contract.

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicU8, Ordering},
    },
    time::Duration,
};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use sha2::{Digest as _, Sha256};
use web_time::{SystemTime, UNIX_EPOCH};
use zeroize::Zeroizing;

use crate::{
    AccountDetail, AccountSessionState, AccountView, LoginAuthorization, ProfilePhotoStatus,
};

/// How long one login transaction waits before expiring.
pub const LOGIN_TIMEOUT: Duration = Duration::from_secs(600);
const NATIVE_CLIENT_ID: &str = "tlnlg2amke4k2v9v2k84vvg87";
const AUTH_ISSUER: &str = "https://cognito-idp.us-east-1.amazonaws.com/us-east-1_05pNG4EOF";
const HOSTED_SIGN_IN_ORIGIN: &str = "https://auth.aeristerminal.com";
use crate::AccountOpResult;
const PKCE_STORAGE_KEY: &str = "aeris.web.pkce";

/// Restore readiness classification for startup health.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum AccountRestoreReadiness {
    Pending = 0,
    Ready = 1,
    Failed = 2,
}

/// Identity-provider configuration for one account service.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AccountServiceConfig {
    issuer: String,
    hosted_origin: String,
    client_id: String,
}

impl AccountServiceConfig {
    #[must_use]
    pub fn production() -> Self {
        Self {
            issuer: AUTH_ISSUER.to_string(),
            hosted_origin: HOSTED_SIGN_IN_ORIGIN.to_string(),
            client_id: NATIVE_CLIENT_ID.to_string(),
        }
    }

    /// Creates a validated configuration.
    ///
    /// # Errors
    /// Returns an error when URLs are not HTTPS or the client ID is empty.
    pub fn try_new(
        issuer: impl Into<String>,
        hosted_origin: impl Into<String>,
        client_id: impl Into<String>,
    ) -> AccountOpResult<Self> {
        let config = Self {
            issuer: issuer.into(),
            hosted_origin: hosted_origin.into(),
            client_id: client_id.into(),
        };
        if !config.issuer.starts_with("https://")
            || !config.hosted_origin.starts_with("https://")
            || config.client_id.trim().is_empty()
        {
            return Err("account service configuration is invalid".to_string());
        }
        Ok(config)
    }
}

/// Typed error returned by [`AccountService::bearer_token`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SessionAuthError {
    SignedOut,
    Offline,
    Expired,
    Unavailable,
}

impl std::fmt::Display for SessionAuthError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SignedOut => {
                f.write_str("Sign in to your Aeris account to use the AI Assistant.")
            }
            Self::Offline => f.write_str(
                "Unable to refresh your Aeris account session; check your internet connection.",
            ),
            Self::Expired => f.write_str("Your Aeris session expired; please sign in again."),
            Self::Unavailable => f.write_str("Session token unavailable; please sign in again."),
        }
    }
}

impl std::error::Error for SessionAuthError {}

/// No-op refresh quiesce handle on browser targets.
pub struct AccountRefreshQuiesce;

impl AccountRefreshQuiesce {
    /// Completes immediately on browser targets.
    ///
    /// # Errors
    /// Infallible on browser targets.
    pub fn wait(&self) -> AccountOpResult {
        Ok(())
    }

    pub fn retain_until_process_exit(self) {}
}

struct WebSessionState {
    view: AccountView,
    bearer: Option<Zeroizing<String>>,
}

/// Browser-side account session shared by the GPUI web terminal.
#[derive(Clone)]
pub struct AccountService {
    config: AccountServiceConfig,
    readiness: Arc<AtomicU8>,
    state: Arc<Mutex<WebSessionState>>,
}

impl AccountService {
    #[must_use]
    pub fn new(config: AccountServiceConfig) -> Self {
        Self {
            config,
            readiness: Arc::new(AtomicU8::new(AccountRestoreReadiness::Ready as u8)),
            state: Arc::new(Mutex::new(WebSessionState {
                view: signed_out_view(),
                bearer: None,
            })),
        }
    }

    pub fn start_restore(&self) {
        self.readiness
            .store(AccountRestoreReadiness::Ready as u8, Ordering::Release);
        let Some((code, state)) = read_oauth_callback_params() else {
            return;
        };
        let Some((expected_state, verifier, redirect_uri)) = take_stored_pkce() else {
            return;
        };
        if state != expected_state {
            return;
        }
        let service = self.clone();
        let token_url = format!("{}/oauth2/token", self.config.hosted_origin);
        let client_id = self.config.client_id.clone();
        wasm_bindgen_futures::spawn_local(async move {
            let body = format!(
                "grant_type=authorization_code&client_id={}&code={}&redirect_uri={}&code_verifier={}",
                percent_encode(&client_id),
                percent_encode(&code),
                percent_encode(&redirect_uri),
                percent_encode(&verifier),
            );
            let headers = [("Content-Type", "application/x-www-form-urlencoded")];
            let Ok(response) = aeris_platform_runtime::fetch_bytes(
                "POST",
                &token_url,
                &headers,
                Some(body.as_bytes()),
            )
            .await
            else {
                return;
            };
            if !(200..300).contains(&response.status) {
                return;
            }
            let Ok(text) = response.into_text() else {
                return;
            };
            let Ok(json) = serde_json::from_str::<serde_json::Value>(&text) else {
                return;
            };
            let Some(id_token) = json.get("id_token").and_then(serde_json::Value::as_str) else {
                return;
            };
            if let Some(view) = decode_jwt_view(id_token) {
                let mut guard = service
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard.bearer = Some(Zeroizing::new(id_token.to_string()));
                guard.view = view;
            }
        });
    }

    #[must_use]
    pub fn restore_readiness(&self) -> AccountRestoreReadiness {
        match self.readiness.load(Ordering::Acquire) {
            1 => AccountRestoreReadiness::Ready,
            2 => AccountRestoreReadiness::Failed,
            _ => AccountRestoreReadiness::Pending,
        }
    }

    /// Returns a no-op refresh quiesce guard on browser targets.
    ///
    /// # Errors
    /// Infallible on browser targets.
    pub fn begin_refresh_quiesce(&self) -> AccountOpResult<AccountRefreshQuiesce> {
        Ok(AccountRefreshQuiesce)
    }

    #[must_use]
    pub fn try_is_authenticated(&self) -> Option<bool> {
        self.state.try_lock().ok().map(|guard| {
            matches!(
                guard.view.state,
                AccountSessionState::Active | AccountSessionState::Offline
            )
        })
    }

    #[must_use]
    pub fn is_authenticated(&self) -> bool {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        matches!(
            guard.view.state,
            AccountSessionState::Active | AccountSessionState::Offline
        )
    }

    /// Returns the active Cognito bearer token when signed in.
    ///
    /// # Errors
    /// Returns [`SessionAuthError::SignedOut`] when no session is active.
    pub fn bearer_token(&self) -> Result<Zeroizing<String>, SessionAuthError> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .bearer
            .clone()
            .ok_or(SessionAuthError::SignedOut)
    }

    /// Builds a browser PKCE authorization URL for Cognito hosted sign-in.
    ///
    /// # Errors
    /// Returns an error when randomness or browser origin is unavailable.
    pub fn begin_login(&self, request_generation: u64) -> AccountOpResult<LoginAuthorization> {
        let state = random_url_token(24)?;
        let verifier = random_url_token(48)?;
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let redirect_uri = browser_redirect_uri()?;
        store_pkce(&state, &verifier, &redirect_uri);
        let authorization_url = format!(
            "{}/oauth2/authorize?response_type=code&client_id={}&redirect_uri={}&scope={}&state={}&code_challenge_method=S256&code_challenge={}",
            self.config.hosted_origin,
            percent_encode(&self.config.client_id),
            percent_encode(&redirect_uri),
            percent_encode("openid email profile"),
            percent_encode(&state),
            percent_encode(&challenge),
        );
        let expires_unix_seconds = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs())
            .saturating_add(LOGIN_TIMEOUT.as_secs());
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.view.state = AccountSessionState::Authorizing;
        guard.view.detail = AccountDetail::WaitingForBrowserAuthorization;
        guard.view.request_generation = request_generation;
        Ok(LoginAuthorization {
            request_generation,
            authorization_url,
            expires_unix_seconds,
        })
    }

    /// Cancels an in-flight browser sign-in attempt.
    ///
    /// # Errors
    /// Infallible on browser targets.
    pub fn cancel_login(&self, _request_generation: u64) -> AccountOpResult {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.view.state == AccountSessionState::Authorizing {
            guard.view = signed_out_view();
            guard.view.detail = AccountDetail::SignInCancelled;
        }
        Ok(())
    }

    #[must_use]
    pub fn account_status(&self) -> AccountView {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .view
            .clone()
    }

    #[must_use]
    pub fn request_profile_refresh(&self) -> AccountView {
        self.account_status()
    }

    /// Clears the active in-memory browser session.
    ///
    /// # Errors
    /// Infallible on browser targets.
    pub fn sign_out(&self) -> AccountOpResult<AccountView> {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.bearer = None;
        guard.view = signed_out_view();
        Ok(guard.view.clone())
    }
}

fn signed_out_view() -> AccountView {
    AccountView {
        state: AccountSessionState::SignedOut,
        detail: AccountDetail::SignedOut,
        photo: ProfilePhotoStatus::default(),
        ..AccountView::default()
    }
}

fn random_url_token(bytes: usize) -> AccountOpResult<String> {
    let mut buffer = vec![0_u8; bytes];
    getrandom::fill(&mut buffer).map_err(|_| "browser randomness is unavailable".to_string())?;
    Ok(URL_SAFE_NO_PAD.encode(buffer))
}

fn browser_redirect_uri() -> AccountOpResult<String> {
    let window = web_sys::window().ok_or_else(|| "browser window is unavailable".to_string())?;
    let origin = window
        .location()
        .origin()
        .map_err(|_| "browser origin is unavailable".to_string())?;
    Ok(format!("{origin}/"))
}

fn store_pkce(state: &str, verifier: &str, redirect_uri: &str) {
    if let Some(storage) = web_sys::window().and_then(|w| w.session_storage().ok().flatten()) {
        let payload = serde_json::json!({
            "state": state,
            "verifier": verifier,
            "redirect_uri": redirect_uri,
        });
        drop(storage.set_item(PKCE_STORAGE_KEY, &payload.to_string()));
    }
}

fn take_stored_pkce() -> Option<(String, String, String)> {
    let storage = web_sys::window()?.session_storage().ok()??;
    let raw = storage.get_item(PKCE_STORAGE_KEY).ok()??;
    drop(storage.remove_item(PKCE_STORAGE_KEY));
    let value: serde_json::Value = serde_json::from_str(&raw).ok()?;
    Some((
        value.get("state")?.as_str()?.to_string(),
        value.get("verifier")?.as_str()?.to_string(),
        value.get("redirect_uri")?.as_str()?.to_string(),
    ))
}

fn read_oauth_callback_params() -> Option<(String, String)> {
    let search = web_sys::window()?.location().search().ok()?;
    let query = search.strip_prefix('?')?;
    let mut code = None;
    let mut state = None;
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            match k {
                "code" => code = Some(v.to_string()),
                "state" => state = Some(v.to_string()),
                _ => {}
            }
        }
    }
    Some((code?, state?))
}

fn decode_jwt_view(token: &str) -> Option<AccountView> {
    let payload_b64 = token.split('.').nth(1)?;
    let payload_bytes = URL_SAFE_NO_PAD.decode(payload_b64).ok()?;
    let claims: serde_json::Value = serde_json::from_slice(&payload_bytes).ok()?;
    let account_id = claims.get("sub")?.as_str()?.to_string();
    let email = claims
        .get("email")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_string();
    let display_name = claims
        .get("name")
        .or_else(|| claims.get("preferred_username"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or(&email)
        .to_string();
    let plan_id = claims
        .get("custom:plan")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("free")
        .to_string();
    Some(AccountView {
        state: AccountSessionState::Active,
        account_id,
        plan_id,
        detail: AccountDetail::SignedIn,
        request_generation: 0,
        display_name,
        email,
        photo_url: String::new(),
        photo: ProfilePhotoStatus::default(),
    })
}

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push('%');
            drop(std::fmt::Write::write_fmt(
                &mut out,
                format_args!("{byte:02X}"),
            ));
        }
    }
    out
}
