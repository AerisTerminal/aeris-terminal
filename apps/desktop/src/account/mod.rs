//! Desktop-owned account presentation over one in-process account runtime.
//!
//! Network and credential work stays off the GPUI thread, but there is no
//! secondary process, local transport, or reconnect/replay layer. The account
//! session paces its own status fetches and wakes registered windows when its
//! presentation changes; windows never poll it.

mod plan;

pub use plan::{PlanPolicy, plan_policy};

use aeris_observability::diagnostic;
#[cfg(not(target_family = "wasm"))]
use std::{
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
    },
    time::Duration,
};
#[cfg(target_family = "wasm")]
use std::{
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    time::Duration,
};
use web_time::Instant;

use aeris_account_runtime::AccountService;
use aeris_account_runtime::{
    AccountDetail, AccountSessionState, AccountView, LoginAuthorization, ProfilePhoto,
    ProfilePhotoFormat, ProfilePhotoStatus,
};
use aeris_localization::{runtime, tr, trading};

type AccountChangeCallback = dyn Fn() + Send + Sync;

/// A window's account-change callback. The session holds it weakly.
pub type AccountChangeWake = Arc<AccountChangeCallback>;

/// Most change wakes one session holds at once: the sign-in window and each
/// workspace window register one.
const MAXIMUM_CHANGE_WAKES: usize = 8;

/// Production account hub used by the native Manage Profile action.
pub const MANAGE_PROFILE_URL: &str = "https://aeristerminal.com/account/";

/// Whether this process gates the workspace behind sign-in. A validation data
/// root never reaches the identity provider or a saved session, so it runs
/// without an account session; an unresolved data root fails closed.
#[must_use]
pub fn sign_in_required() -> bool {
    sign_in_required_for(
        aeris_platform_runtime::active_data_root()
            .ok()
            .map(aeris_platform_runtime::DataRoot::mode),
    )
}

fn sign_in_required_for(data_root: Option<&aeris_platform_runtime::DataRootMode>) -> bool {
    !matches!(
        data_root,
        Some(aeris_platform_runtime::DataRootMode::Validation { .. })
    )
}

/// Opens the production account hub on a background thread. The GPUI thread
/// never performs browser/process work.
///
/// # Errors
///
/// Returns an error when the background browser worker cannot be started.
pub fn open_manage_profile() -> Result<(), String> {
    #[cfg(target_family = "wasm")]
    {
        if let Err(error) = aeris_platform_runtime::open_system_browser(MANAGE_PROFILE_URL) {
            diagnostic!("Aeris profile browser open degraded: {error}");
        }
        Ok(())
    }
    #[cfg(not(target_family = "wasm"))]
    {
        std::thread::Builder::new()
            .name("aeris-open-profile".to_string())
            .spawn(|| {
                if let Err(error) = aeris_platform_runtime::open_system_browser(MANAGE_PROFILE_URL)
                {
                    diagnostic!("Aeris profile browser open degraded: {error}");
                }
            })
            .map(|_| ())
            .map_err(|_| tr!(trading::PROFILE_OPEN_FAILED).to_string())
    }
}

/// Starts one runtime-owned login transaction and opens the returned
/// authorization URL in the system browser from the account-client worker.
///
/// Returns the runtime authorization reply for expiry display. The browser
/// launch runs bounded off the GPUI thread: a missing launcher, a nonzero launcher
/// exit, or a hung launcher is reported, and a hung launcher is killed.
///
/// # Errors
///
/// Returns an error when the account-runtime request fails or no system browser
/// can be launched.
pub fn start_login(
    service: &AccountService,
    request_generation: u64,
) -> Result<LoginAuthorization, String> {
    let authorization = service.begin_login(request_generation)?;
    if let Err(error) = open_login_browser_with(
        &authorization.authorization_url,
        aeris_platform_runtime::open_system_browser,
    ) {
        if service
            .cancel_login(authorization.request_generation)
            .is_err()
        {
            diagnostic!("Aeris login cancellation after browser failure degraded");
        }
        return Err(error);
    }
    Ok(authorization)
}

fn open_login_browser_with(
    url: &str,
    open_browser: impl FnOnce(&str) -> Result<(), String>,
) -> Result<(), String> {
    if url.is_empty() || url.len() > aeris_platform_runtime::MAXIMUM_AUTHORIZATION_URL_BYTES {
        return Err(tr!(trading::INVALID_AUTHORIZATION_URL).to_string());
    }
    open_browser(url).map_err(|_| tr!(trading::BROWSER_OPEN_FAILED).to_string())
}

/// Cancels one pending account-runtime-owned login transaction.
///
/// # Errors
///
/// Returns an error when no matching transaction is pending.
pub fn cancel_login(
    service: &AccountService,
    request_generation: u64,
) -> Result<AccountView, String> {
    service.cancel_login(request_generation)?;
    Ok(service.account_status())
}

/// Human-readable label for one account session state.
#[must_use]
pub fn account_state_label(state: AccountSessionState) -> &'static str {
    match state {
        AccountSessionState::SignedOut => tr!(trading::STATE_SIGNED_OUT),
        AccountSessionState::Authorizing => tr!(trading::STATE_AUTHORIZING),
        AccountSessionState::Active => tr!(trading::STATE_SIGNED_IN),
        AccountSessionState::Offline => tr!(trading::STATE_OFFLINE),
        AccountSessionState::ReauthenticationRequired => tr!(trading::STATE_SIGN_IN_REQUIRED),
        AccountSessionState::TerminalError => tr!(trading::STATE_SIGN_IN_UNAVAILABLE),
    }
}

/// Human-readable action for one sanitized account view.
#[must_use]
pub fn account_action_label(view: &AccountView) -> &'static str {
    match view.state {
        AccountSessionState::Active | AccountSessionState::Offline => tr!(trading::ACTION_ACCOUNT),
        AccountSessionState::Authorizing => tr!(trading::ACTION_WAITING),
        _ => tr!(trading::ACTION_SIGN_IN),
    }
}

/// Localized detail for one runtime-owned account detail. `Failure` payloads
/// are already-redacted runtime error messages and pass through as authored.
#[must_use]
fn account_detail_text(detail: &AccountDetail) -> String {
    match detail {
        AccountDetail::None => String::new(),
        AccountDetail::SignedOut => tr!(runtime::ACCOUNT_DETAIL_SIGNED_OUT).to_string(),
        AccountDetail::RestoringSavedSignIn => {
            tr!(runtime::ACCOUNT_DETAIL_RESTORING_SAVED_SIGN_IN).to_string()
        }
        AccountDetail::SignedInVerifyingSavedSession => {
            tr!(runtime::ACCOUNT_DETAIL_SIGNED_IN_VERIFYING_SAVED_SESSION).to_string()
        }
        AccountDetail::SignedIn => tr!(runtime::ACCOUNT_DETAIL_SIGNED_IN).to_string(),
        AccountDetail::SignedInOfflineReconnecting => {
            tr!(runtime::ACCOUNT_DETAIL_SIGNED_IN_OFFLINE_RECONNECTING).to_string()
        }
        AccountDetail::WaitingForBrowserAuthorization => {
            tr!(runtime::ACCOUNT_DETAIL_WAITING_FOR_BROWSER_AUTHORIZATION).to_string()
        }
        AccountDetail::CompletingSignIn => {
            tr!(runtime::ACCOUNT_DETAIL_COMPLETING_SIGN_IN).to_string()
        }
        AccountDetail::SignInCancelled => {
            tr!(runtime::ACCOUNT_DETAIL_SIGN_IN_CANCELLED).to_string()
        }
        AccountDetail::SignInTimedOut => tr!(runtime::ACCOUNT_DETAIL_SIGN_IN_TIMED_OUT).to_string(),
        AccountDetail::SignInWorkerCouldNotStart => {
            tr!(runtime::ACCOUNT_DETAIL_SIGN_IN_WORKER_COULD_NOT_START).to_string()
        }
        AccountDetail::AccountStateUnavailable => {
            tr!(runtime::ACCOUNT_DETAIL_ACCOUNT_STATE_UNAVAILABLE).to_string()
        }
        AccountDetail::CredentialStorageUnavailableSignInAgain => {
            tr!(runtime::ACCOUNT_DETAIL_CREDENTIAL_STORAGE_UNAVAILABLE_SIGN_IN_AGAIN).to_string()
        }
        AccountDetail::CredentialStorageUnavailableRetrySignIn => {
            tr!(runtime::ACCOUNT_DETAIL_CREDENTIAL_STORAGE_UNAVAILABLE_RETRY_SIGN_IN).to_string()
        }
        AccountDetail::SavedSignInExpired => {
            tr!(runtime::ACCOUNT_DETAIL_SAVED_SIGN_IN_EXPIRED).to_string()
        }
        AccountDetail::SignInExpired => tr!(runtime::ACCOUNT_DETAIL_SIGN_IN_EXPIRED).to_string(),
        AccountDetail::SavedSignInRetireFailed => {
            tr!(runtime::ACCOUNT_DETAIL_SAVED_SIGN_IN_RETIRE_FAILED).to_string()
        }
        AccountDetail::SignInExpiredRetireFailed => {
            tr!(runtime::ACCOUNT_DETAIL_SIGN_IN_EXPIRED_RETIRE_FAILED).to_string()
        }
        AccountDetail::SignOutCleanupAttention => {
            tr!(runtime::ACCOUNT_DETAIL_SIGN_OUT_CLEANUP_ATTENTION).to_string()
        }
        AccountDetail::SavedSignInCleanupUnavailable => {
            tr!(runtime::ACCOUNT_DETAIL_SAVED_SIGN_IN_CLEANUP_UNAVAILABLE).to_string()
        }
        AccountDetail::RestoreCouldNotStart => {
            tr!(runtime::ACCOUNT_DETAIL_RESTORE_COULD_NOT_START).to_string()
        }
        AccountDetail::SavedSignInUnverifiedConnection => {
            tr!(runtime::ACCOUNT_DETAIL_SAVED_SIGN_IN_UNVERIFIED_CONNECTION).to_string()
        }
        AccountDetail::SavedSignInUnverified => {
            tr!(runtime::ACCOUNT_DETAIL_SAVED_SIGN_IN_UNVERIFIED).to_string()
        }
        AccountDetail::Failure(message) => message.clone(),
    }
}

/// Presentation snapshot used when no account session is installed.
#[must_use]
pub fn unavailable_presentation() -> AccountPresentation {
    AccountPresentation {
        action: tr!(trading::VALIDATION_ACTION),
        state: tr!(trading::VALIDATION_STATE),
        plan: tr!(trading::PLAN_NONE),
        session: None,
        detail: String::new(),
        account_id: String::new(),
        display_name: String::new(),
        email: String::new(),
        avatar: None,
        pending: false,
    }
}

/// Derives avatar initials from the verified profile. The first
/// alphanumeric character of up to two name parts wins; the email local
/// part backs it up. Never empty, so the avatar always has content when
/// the photo is absent or fails to load.
#[must_use]
pub fn profile_initials(display_name: &str, email: &str) -> String {
    let mut initials = String::new();
    for part in display_name.split_whitespace() {
        if let Some(first) = part.chars().find(|ch| ch.is_alphanumeric()) {
            initials.push(first);
            if initials.chars().count() >= 2 {
                break;
            }
        }
    }
    if initials.is_empty() {
        let local = email.split('@').next().unwrap_or("");
        for first in local.chars().filter(|ch| ch.is_alphanumeric()).take(2) {
            initials.push(first);
        }
    }
    if initials.is_empty() {
        initials.push('A');
    }
    initials.to_uppercase()
}

/// The account runtime's profile photo as a GPUI image, built once per photo
/// so rendering never copies or hashes the bytes. GPUI decodes it off the UI
/// thread; until then, or when decoding fails, the initials stay visible.
#[derive(Clone)]
pub struct AccountAvatar {
    photo: ProfilePhoto,
    image: Arc<gpui::Image>,
}

impl AccountAvatar {
    #[must_use]
    pub fn new(photo: ProfilePhoto) -> Self {
        let format = match photo.format() {
            ProfilePhotoFormat::Png => gpui::ImageFormat::Png,
            ProfilePhotoFormat::Jpeg => gpui::ImageFormat::Jpeg,
            ProfilePhotoFormat::Gif => gpui::ImageFormat::Gif,
            ProfilePhotoFormat::Webp => gpui::ImageFormat::Webp,
        };
        let image = Arc::new(gpui::Image::from_bytes(format, photo.bytes().to_vec()));
        Self { photo, image }
    }

    #[must_use]
    pub fn image(&self) -> Arc<gpui::Image> {
        Arc::clone(&self.image)
    }
}

impl std::fmt::Debug for AccountAvatar {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AccountAvatar")
            .field("photo", &self.photo)
            .finish_non_exhaustive()
    }
}

/// Owned settings-menu state for one account session.
#[derive(Clone, Debug)]
pub struct AccountMenuState {
    /// Row presentation snapshot.
    pub presentation: AccountPresentation,
    /// Latest redacted account error, if any.
    pub error: Option<String>,
    /// Whether durable sign-out cleanup is still unresolved and can be retried.
    pub retry_sign_out: bool,
    /// Whether an account session is installed. Validation runs have none.
    pub sign_in_enabled: bool,
}

impl AccountMenuState {
    /// Returns whether the session is signed in.
    #[must_use]
    pub fn signed_in(&self) -> bool {
        matches!(
            self.presentation.session,
            Some(AccountSessionState::Active | AccountSessionState::Offline)
        )
    }

    /// Returns whether the session is signed in and online, which network actions need.
    #[must_use]
    pub fn online(&self) -> bool {
        matches!(self.presentation.session, Some(AccountSessionState::Active))
    }

    /// Returns whether the session is waiting on the browser.
    #[must_use]
    pub fn authorizing(&self) -> bool {
        self.presentation.session == Some(AccountSessionState::Authorizing)
    }

    /// Returns whether the session is signed in but the identity provider is unreachable.
    #[must_use]
    pub fn offline(&self) -> bool {
        self.presentation.session == Some(AccountSessionState::Offline)
    }

    /// Returns whether the panel hides identity metadata. A plain signed-out
    /// session keeps signed-out status and plan metadata hidden; global menu
    /// actions may still render. Every other state names itself so the trader
    /// knows what happened.
    #[must_use]
    pub fn hides_identity(&self) -> bool {
        self.presentation.session == Some(AccountSessionState::SignedOut)
    }
}

/// Menu state used when no account session is installed.
#[must_use]
pub fn unavailable_menu_state() -> AccountMenuState {
    AccountMenuState {
        presentation: unavailable_presentation(),
        error: None,
        retry_sign_out: false,
        sign_in_enabled: false,
    }
}

/// Human-readable plan label for one sanitized internal plan identity.
/// Unknown values stay generic: vendor price IDs never reach this boundary.
#[must_use]
pub fn sanitized_plan_label(plan_id: &str) -> &'static str {
    match plan_id {
        "" => tr!(trading::PLAN_NONE),
        "unlimited" => tr!(trading::PLAN_UNLIMITED),
        _ => tr!(trading::PLAN_UNKNOWN),
    }
}

/// Bounded account worker command.
#[derive(Clone, Debug)]
enum AccountRequest {
    BeginLogin { generation: u64 },
    CancelLogin { generation: u64 },
    ReopenBrowser { authorization_url: String },
    RefreshStatus { seq: u64, epoch: u64 },
    RefreshProfile { epoch: u64 },
    SignOut,
}

/// Bounded account worker outcome. Status outcomes echo the fetch slot so
/// cancellation, retries, and sign-out cannot be overwritten by stale
/// results.
#[derive(Debug)]
enum AccountResponse {
    Authorized(LoginAuthorization),
    BrowserReopened,
    LoginActionFailed(String),
    Status {
        view: AccountView,
        seq: u64,
        epoch: u64,
    },
    // Only the scripted runtime can fail to read a status. The local service
    // returns its current view even when a remote request failed.
    #[cfg(test)]
    StatusFailed {
        seq: u64,
        epoch: u64,
        error: String,
    },
    ProfileRefreshQueued {
        view: AccountView,
        epoch: u64,
    },
    Cancelled(AccountView),
    SignedOut(AccountView),
    SignOutFailed {
        view: AccountView,
        error: String,
    },
    Failed(String),
}

#[derive(Clone, Debug)]
enum AccountError {
    Transient(String),
    LoginAction(String),
    SignOutCleanup(String),
}

impl AccountError {
    fn message(&self) -> &str {
        match self {
            Self::Transient(message)
            | Self::LoginAction(message)
            | Self::SignOutCleanup(message) => message,
        }
    }

    fn is_sign_out_cleanup(&self) -> bool {
        matches!(self, Self::SignOutCleanup(_))
    }
}

/// Presentation snapshot for account rendering.
#[derive(Clone, Debug)]
pub struct AccountPresentation {
    /// Action label for the settings row.
    pub action: &'static str,
    /// State label for the settings row.
    pub state: &'static str,
    /// Plan label for the settings row.
    pub plan: &'static str,
    /// The session state the labels describe; `None` when no account session is installed.
    pub session: Option<AccountSessionState>,
    /// Redacted engine detail for the settings row.
    pub detail: String,
    /// Verified account subject that cloud scripts name as their publisher; empty unless
    /// signed in.
    pub account_id: String,
    /// Verified display name; empty unless signed in.
    pub display_name: String,
    /// Verified email; empty unless signed in.
    pub email: String,
    /// Verified profile photo; present only while signed in with a loaded photo.
    pub avatar: Option<AccountAvatar>,
    /// Whether an account-runtime request is in flight.
    pub pending: bool,
}

struct AccountShared {
    generation: AtomicU64,
    pending: AtomicBool,
    view: Mutex<AccountView>,
    /// The image for `view`'s loaded photo. Lock order: `view`, then `avatar`.
    avatar: Mutex<Option<AccountAvatar>>,
    error: Mutex<Option<AccountError>>,
    last_status_poll: Mutex<Instant>,
    profile_refresh_until: Mutex<Option<Instant>>,
    request_at: Mutex<Instant>,
    authorization_url: Mutex<Option<String>>,
    /// Bumped on every Begin/Cancel/SignOut submission. Status replies
    /// from an older epoch are stale and drop without touching state.
    epoch: AtomicU64,
    /// Whether one status fetch owns the reply slot.
    status_in_flight: AtomicBool,
    /// Sequence of the latest status fetch.
    status_seq: AtomicU64,
    /// False until the first authoritative account-status reply arrives from
    /// the account runtime. The local default `SignedOut` view is not a real
    /// startup authentication result.
    initial_status_resolved: AtomicBool,
    /// Whether a browser transaction is open. Set when the account runtime accepts
    /// the login request, cleared when the view leaves Authorizing.
    login_open: AtomicBool,
    requests: SyncSender<AccountRequest>,
    /// Wakes the poller early so it re-plans its next tick.
    poller: SyncSender<PollerEvent>,
    change_wakes: Mutex<Vec<Weak<AccountChangeCallback>>>,
}

/// What the account poller thread receives: a worker reply, or a request to
/// re-plan its next tick after a new request started.
enum PollerEvent {
    Response(Box<AccountResponse>),
    Replan,
}

/// Bounds how long one request may stay in flight. The account runtime answers
/// each command through a bounded worker path; the browser authorization wait
/// happens independently. Anything longer is a wedged worker, never a slow login.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

fn unix_millis() -> u64 {
    web_time::SystemTime::now()
        .duration_since(web_time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            elapsed.as_millis().try_into().unwrap_or(u64::MAX)
        })
}

fn signed_out_view() -> AccountView {
    AccountView {
        state: AccountSessionState::SignedOut,
        account_id: String::new(),
        plan_id: String::new(),
        detail: AccountDetail::None,
        request_generation: 0,
        display_name: String::new(),
        email: String::new(),
        photo_url: String::new(),
        photo: ProfilePhotoStatus::Absent,
    }
}

/// One desktop-owned account session shared by all windows.
#[derive(Clone)]
pub struct DesktopAccount {
    shared: Arc<AccountShared>,
    authoritative_runtime: Option<AccountService>,
}

/// How often the runtime account view refreshes while a browser transaction is open.
/// Fast enough that runtime completion reaches the UI within a frame
/// budget, slow enough to keep one bounded runtime fetch in flight. Idle
/// sessions poll slowly for restore and expiry.
const STATUS_POLL_INTERVAL: Duration = Duration::from_millis(250);
const INITIAL_STATUS_POLL_INTERVAL: Duration = Duration::from_millis(500);
/// Briefly poll the runtime faster after returning from Manage Profile so a
/// completed runtime-owned refresh reaches presentation promptly.
const PROFILE_REFRESH_POLL_INTERVAL: Duration = Duration::from_millis(500);
const PROFILE_REFRESH_POLL_WINDOW: Duration = Duration::from_secs(10);
/// Idle refresh so restored sessions and runtime expiry reach the UI.
const IDLE_STATUS_POLL_INTERVAL: Duration = Duration::from_secs(30);

/// When the poller ticks.
#[derive(Clone, Copy)]
enum Cadence {
    /// After every event and whenever the next fetch or request deadline is due.
    Paced,
    /// Only after events, so tests that apply replies directly see no
    /// background fetches.
    #[cfg(test)]
    OnEvents,
}

impl DesktopAccount {
    /// Creates one account session for the desktop instance.
    /// # Errors
    ///
    /// Returns an error when the background account client cannot start.
    pub fn install(service: AccountService) -> Result<Self, String> {
        service.start_restore();
        let handler = service.clone();
        Self::spawn_with_runtime(
            move |request| handle_account_request(&handler, request),
            Some(service),
            Cadence::Paced,
        )
    }

    /// Returns whether the engine has verified a usable account session.
    /// The desktop uses this as its hard boundary before creating any
    /// workspace or market worker.
    #[must_use]
    pub fn authenticated(&self) -> bool {
        if let Some(runtime) = &self.authoritative_runtime {
            let presentation = self
                .shared
                .view
                .lock()
                .map_or_else(|_| signed_out_view(), |view| view.clone());
            return resolve_authoritative_authentication(
                runtime.try_is_authenticated(),
                &presentation,
            );
        }
        self.shared
            .view
            .lock()
            .is_ok_and(|view| account_view_authenticated(&view))
    }

    /// Whether startup is still waiting for the account runtime's first
    /// authoritative account status.
    #[must_use]
    pub fn verification_pending(&self) -> bool {
        verification_pending(&self.shared)
    }

    /// Spawns one isolated session with a scripted worker that ticks only
    /// after events. Production uses [`handle_account_request`]; tests inject
    /// a fake runtime handler.
    #[cfg(test)]
    fn spawn_with(
        handle: impl Fn(AccountRequest) -> AccountResponse + Send + 'static,
    ) -> Result<Self, String> {
        Self::spawn_with_runtime(handle, None, Cadence::OnEvents)
    }

    fn spawn_with_runtime(
        handle: impl Fn(AccountRequest) -> AccountResponse + Send + 'static,
        authoritative_runtime: Option<AccountService>,
        cadence: Cadence,
    ) -> Result<Self, String> {
        let (request_tx, request_rx) = mpsc::sync_channel(2);
        let (result_tx, result_rx) = mpsc::sync_channel(2);
        let poller_tx = result_tx.clone();
        #[cfg(not(target_family = "wasm"))]
        std::thread::Builder::new()
            .name("aeris-account-client".to_string())
            .spawn(move || run_account_client_with(&request_rx, &result_tx, handle))
            .map_err(|_| tr!(trading::ACCOUNT_CLIENT_START_FAILED).to_string())?;
        // Generations seed from the wall clock so a fresh desktop process
        // always supersedes generations from a previous process lifetime.
        // Persisted account generations can survive a desktop restart; restarting
        // the counter at zero would make the first sign-in look retired.
        let now = Instant::now();
        let shared = Arc::new(AccountShared {
            generation: AtomicU64::new(unix_millis()),
            pending: AtomicBool::new(false),
            view: Mutex::new(signed_out_view()),
            avatar: Mutex::new(None),
            error: Mutex::new(None),
            last_status_poll: Mutex::new(now),
            profile_refresh_until: Mutex::new(None),
            request_at: Mutex::new(now),
            authorization_url: Mutex::new(None),
            epoch: AtomicU64::new(0),
            status_in_flight: AtomicBool::new(false),
            status_seq: AtomicU64::new(0),
            initial_status_resolved: AtomicBool::new(false),
            login_open: AtomicBool::new(false),
            requests: request_tx,
            poller: poller_tx,
            change_wakes: Mutex::new(Vec::new()),
        });
        // The poller holds the session weakly: once every handle is dropped,
        // the worker's request queue closes and both threads exit.
        let poller = Arc::downgrade(&shared);
        #[cfg(not(target_family = "wasm"))]
        std::thread::Builder::new()
            .name("aeris-account-poller".to_string())
            .spawn(move || run_account_poller(&poller, &result_rx, cadence))
            .map_err(|_| tr!(trading::ACCOUNT_CLIENT_START_FAILED).to_string())?;
        #[cfg(target_family = "wasm")]
        {
            drop(cadence);
            wasm_bindgen_futures::spawn_local(async move {
                run_web_account_loop(poller, request_rx, result_tx, result_rx, handle).await;
            });
        }
        // Fetch engine state at startup so a restored session (or an
        // runtime expiry) reaches the UI on the first frames.
        queue_status(&shared);
        Ok(Self {
            shared,
            authoritative_runtime,
        })
    }

    /// Registers a callback that runs on the account poller thread after
    /// every presentation change. The session keeps only a weak reference,
    /// so dropping the caller's last `Arc` unregisters it.
    ///
    /// # Errors
    ///
    /// Returns an error when the session already holds its maximum number
    /// of live wakes.
    pub fn register_change_wake(&self, wake: &AccountChangeWake) -> Result<(), String> {
        let mut wakes = self
            .shared
            .change_wakes
            .lock()
            .map_err(|_| tr!(trading::CHANGE_WAKES_UNAVAILABLE).to_string())?;
        wakes.retain(|registered| registered.strong_count() > 0);
        if wakes.len() >= MAXIMUM_CHANGE_WAKES {
            return Err(tr!(trading::CHANGE_WAKES_BOUND, max = MAXIMUM_CHANGE_WAKES));
        }
        wakes.push(Arc::downgrade(wake));
        Ok(())
    }

    /// Returns the owned settings-menu state for rendering.
    #[must_use]
    pub fn menu_state(&self) -> AccountMenuState {
        let (error, retry_sign_out) = account_error_snapshot(&self.shared);
        AccountMenuState {
            presentation: self.presentation(),
            error,
            retry_sign_out,
            sign_in_enabled: true,
        }
    }

    /// Returns the current presentation snapshot for rendering.
    #[must_use]
    pub fn presentation(&self) -> AccountPresentation {
        let (view, avatar) = self.shared.view.lock().map_or_else(
            |_| (signed_out_view(), None),
            |view| {
                let avatar = self
                    .shared
                    .avatar
                    .lock()
                    .ok()
                    .and_then(|avatar| avatar.clone());
                (view.clone(), avatar)
            },
        );
        AccountPresentation {
            action: account_action_label(&view),
            state: account_state_label(view.state),
            plan: sanitized_plan_label(&view.plan_id),
            session: Some(view.state),
            detail: account_detail_text(&view.detail),
            account_id: view.account_id.clone(),
            display_name: view.display_name.clone(),
            email: view.email.clone(),
            avatar,
            pending: self.shared.pending.load(Ordering::Acquire),
        }
    }

    /// Returns the latest redacted account error, if any.
    #[must_use]
    pub fn error(&self) -> Option<String> {
        account_error_snapshot(&self.shared).0
    }

    /// Starts one account-runtime-owned login transaction and opens the browser URL.
    ///
    /// Repeated clicks collapse into the in-flight request; a click while
    /// a transaction is already open reopens the same browser page instead
    /// of stacking a second transaction.
    ///
    /// # Errors
    ///
    /// Returns an error when the worker cannot be reached. The browser
    /// opens on the worker thread.
    pub fn request_sign_in(&self) -> Result<(), String> {
        if self.shared.pending.load(Ordering::Acquire) {
            return Ok(());
        }
        if self.shared.login_open.load(Ordering::Acquire) {
            return self.reopen_browser();
        }
        let generation = self.shared.generation.fetch_add(1, Ordering::AcqRel) + 1;
        self.begin_request(
            AccountRequest::BeginLogin { generation },
            tr!(trading::SIGN_IN_PENDING),
        )
    }

    /// Marks one worker request in flight before queue submission and rolls
    /// back when the queue is full, so a fast reply can never land first
    /// and a failed submission never sticks the UI disabled. Failures land
    /// in the menu error with retry enabled.
    fn begin_request(&self, request: AccountRequest, busy: &str) -> Result<(), String> {
        self.shared.epoch.fetch_add(1, Ordering::AcqRel);
        self.shared.pending.store(true, Ordering::Release);
        if let Ok(mut sent) = self.shared.request_at.lock() {
            *sent = Instant::now();
        }
        if self.shared.requests.try_send(request).is_err() {
            self.shared.pending.store(false, Ordering::Release);
            fail(&self.shared, busy);
            return Err(busy.to_string());
        }
        clear_transient_account_error(&self.shared);
        replan_poller(&self.shared);
        Ok(())
    }

    /// Cancels the pending account-runtime-owned login transaction.
    ///
    /// Runtime state clears immediately and the generation-aware loopback wait
    /// observes that retirement promptly, so retired callbacks cannot sign
    /// the user in and cancelled listeners are not retained until timeout.
    ///
    /// # Errors
    ///
    /// Returns an error when the worker cannot be reached.
    pub fn request_cancel(&self) -> Result<(), String> {
        if self.shared.pending.load(Ordering::Acquire) {
            return Err(tr!(trading::CANCELLATION_PENDING).to_string());
        }
        let generation = self.shared.generation.load(Ordering::Acquire);
        self.begin_request(
            AccountRequest::CancelLogin { generation },
            tr!(trading::CANCELLATION_PENDING),
        )
    }

    /// Reopens the stored authorization URL when the browser window was
    /// lost before approval. Never starts a new engine transaction.
    ///
    /// # Errors
    ///
    /// Returns an error when no bounded authorization URL is retained or the
    /// account-client queue is unavailable. The bounded browser launch runs on
    /// that worker; launcher failure is published through the account error
    /// presentation instead of blocking the GPUI thread.
    pub fn reopen_browser(&self) -> Result<(), String> {
        if self.shared.pending.load(Ordering::Acquire) {
            return Ok(());
        }
        let url = self
            .shared
            .authorization_url
            .lock()
            .ok()
            .and_then(|url| url.clone())
            .filter(|url| {
                !url.is_empty()
                    && url.len() <= aeris_platform_runtime::MAXIMUM_AUTHORIZATION_URL_BYTES
            })
            .ok_or_else(|| tr!(trading::NO_SIGN_IN_PAGE).to_string())?;
        self.begin_request(
            AccountRequest::ReopenBrowser {
                authorization_url: url,
            },
            tr!(trading::REOPEN_PENDING),
        )
    }

    /// Signs out the shared runtime-owned account session.
    ///
    /// # Errors
    ///
    /// Returns an error when a request is already in flight or the worker
    /// cannot be reached.
    pub fn request_sign_out(&self) -> Result<(), String> {
        if self.shared.pending.load(Ordering::Acquire) {
            return Err(tr!(trading::ANOTHER_REQUEST_PENDING).to_string());
        }
        self.begin_request(AccountRequest::SignOut, tr!(trading::REQUEST_PENDING))
    }

    /// Asks the account runtime to refresh the current verified profile on its
    /// background worker. The reply is immediate and carries no
    /// secret/provider identity from the desktop.
    ///
    /// # Errors
    /// Returns an error when no verified account is active or the bounded
    /// desktop worker queue is unavailable.
    pub fn request_profile_refresh(&self) -> Result<(), String> {
        let refreshable = self.shared.view.lock().is_ok_and(|view| {
            matches!(
                view.state,
                AccountSessionState::Active | AccountSessionState::Offline
            )
        });
        if !refreshable {
            return Err(tr!(trading::REFRESH_REQUIRES_SIGN_IN).to_string());
        }
        let epoch = self.shared.epoch.load(Ordering::Acquire);
        self.shared
            .requests
            .try_send(AccountRequest::RefreshProfile { epoch })
            .map_err(|error| match error {
                mpsc::TrySendError::Full(_) => tr!(trading::REFRESH_QUEUED).to_string(),
                mpsc::TrySendError::Disconnected(_) => {
                    tr!(trading::REFRESH_UNAVAILABLE).to_string()
                }
            })
    }

    /// Resumes profile polling after an aborted restart only while the
    /// runtime-owned view still has a verified account. Signed-out teardown
    /// needs no refresh.
    ///
    /// # Errors
    /// Returns an error if the account view is unavailable or a live account
    /// cannot queue its refresh.
    pub fn request_profile_refresh_if_active(&self) -> Result<bool, String> {
        let refreshable = self
            .shared
            .view
            .lock()
            .map_err(|_| tr!(trading::PROFILE_VIEW_UNAVAILABLE).to_string())?
            .state;
        if !matches!(
            refreshable,
            AccountSessionState::Active | AccountSessionState::Offline
        ) {
            return Ok(false);
        }
        self.request_profile_refresh().map(|()| true)
    }
}

/// Runs the account poller: applies worker replies and paces status fetches.
/// Fetches run fast while a browser transaction is open and slowly when idle,
/// so restored sessions and runtime expiry reach the UI without unnecessary
/// runtime requests.
#[cfg(not(target_family = "wasm"))]
fn run_account_poller(
    shared: &Weak<AccountShared>,
    events: &Receiver<PollerEvent>,
    cadence: Cadence,
) {
    let mut wait = Duration::ZERO;
    loop {
        let event = match cadence {
            Cadence::Paced => events.recv_timeout(wait),
            #[cfg(test)]
            Cadence::OnEvents => events.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        let response = match event {
            Ok(PollerEvent::Response(response)) => Some(*response),
            Ok(PollerEvent::Replan) | Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        let Some(shared) = shared.upgrade() else {
            return;
        };
        if let Some(response) = response {
            apply_account_response(&shared, response);
        }
        wait = tick(&shared);
    }
}

#[cfg(target_family = "wasm")]
async fn run_web_account_loop(
    shared: Weak<AccountShared>,
    requests: Receiver<AccountRequest>,
    responses_tx: SyncSender<PollerEvent>,
    events: Receiver<PollerEvent>,
    handle: impl Fn(AccountRequest) -> AccountResponse,
) {
    while let Some(shared_arc) = shared.upgrade() {
        while let Ok(request) = requests.try_recv() {
            let response = handle(request);
            drop(responses_tx.try_send(PollerEvent::Response(Box::new(response))));
        }
        loop {
            match events.try_recv() {
                Ok(PollerEvent::Response(response)) => {
                    apply_account_response(&shared_arc, *response);
                }
                Ok(PollerEvent::Replan) => {}
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => return,
            }
        }
        let wait = tick(&shared_arc);
        drop(shared_arc);
        let delay_ms = wait.as_millis().min(50) as i32;
        aeris_platform_runtime::sleep_ms(delay_ms.max(16)).await;
    }
}

/// Expires a wedged request and queues a due status fetch. Returns how long
/// the poller may wait before the next tick; a reply or a new request wakes
/// it sooner.
fn tick(shared: &AccountShared) -> Duration {
    if shared.pending.load(Ordering::Acquire) {
        let elapsed = shared
            .request_at
            .lock()
            .map_or(REQUEST_TIMEOUT, |sent| sent.elapsed());
        if let Some(remaining) = REQUEST_TIMEOUT.checked_sub(elapsed)
            && !remaining.is_zero()
        {
            return remaining;
        }
        shared.pending.store(false, Ordering::Release);
        fail(shared, tr!(trading::ACCOUNT_REQUEST_TIMEOUT));
    }
    if shared.status_in_flight.load(Ordering::Acquire) {
        return IDLE_STATUS_POLL_INTERVAL;
    }
    let interval = status_poll_interval(shared);
    let elapsed = shared
        .last_status_poll
        .lock()
        .map_or(interval, |last| last.elapsed());
    if let Some(remaining) = interval.checked_sub(elapsed)
        && !remaining.is_zero()
    {
        return remaining;
    }
    queue_status(shared);
    if shared.status_in_flight.load(Ordering::Acquire) {
        IDLE_STATUS_POLL_INTERVAL
    } else {
        // The worker queue was full; retry on the fast cadence.
        STATUS_POLL_INTERVAL
    }
}

fn status_poll_interval(shared: &AccountShared) -> Duration {
    // An open transaction polls fast even before the first status lands;
    // otherwise polling would wait on the view it is meant to fetch.
    let transactional = shared.login_open.load(Ordering::Acquire)
        || shared.view.lock().is_ok_and(|view| is_authorizing(&view));
    // The runtime's photo fetch is bounded, so the faster cadence ends with it.
    let photo_loading = shared
        .view
        .lock()
        .is_ok_and(|view| view.photo == ProfilePhotoStatus::Loading);
    let profile_refresh_active = shared.profile_refresh_until.lock().is_ok_and(|mut until| {
        if until.is_some_and(|deadline| Instant::now() < deadline) {
            true
        } else {
            *until = None;
            false
        }
    });
    if verification_pending(shared) {
        INITIAL_STATUS_POLL_INTERVAL
    } else if transactional {
        STATUS_POLL_INTERVAL
    } else if profile_refresh_active || photo_loading {
        PROFILE_REFRESH_POLL_INTERVAL
    } else {
        IDLE_STATUS_POLL_INTERVAL
    }
}

fn verification_pending(shared: &AccountShared) -> bool {
    !shared.initial_status_resolved.load(Ordering::Acquire)
        || shared.view.lock().is_ok_and(|view| {
            // Generation zero is startup restoration, not a new browser
            // transaction. The first runtime reply can arrive before
            // refresh/link verification finishes.
            view.request_generation == 0 && view.state == AccountSessionState::Authorizing
        })
}

/// Queues one generation-fenced status fetch when the reply slot is free.
/// Best-effort: a full queue retries on the next tick.
fn queue_status(shared: &AccountShared) {
    if shared.status_in_flight.swap(true, Ordering::AcqRel) {
        return;
    }
    let seq = shared.status_seq.fetch_add(1, Ordering::AcqRel) + 1;
    let epoch = shared.epoch.load(Ordering::Acquire);
    if shared
        .requests
        .try_send(AccountRequest::RefreshStatus { seq, epoch })
        .is_err()
    {
        shared.status_in_flight.store(false, Ordering::Release);
        return;
    }
    if let Ok(mut last) = shared.last_status_poll.lock() {
        *last = Instant::now();
    }
}

/// Wakes the poller so it re-plans its next tick. A full queue already holds
/// a wake for it.
fn replan_poller(shared: &AccountShared) {
    if let Err(mpsc::TrySendError::Disconnected(_)) = shared.poller.try_send(PollerEvent::Replan) {
        diagnostic!("Aeris account poller is unavailable");
    }
}

/// Records one actionable failure for the menu error row.
fn fail(shared: &AccountShared, error: &str) {
    set_transient_account_error(shared, error.to_string());
    publish_change(shared);
}

/// Runs every live change wake after a presentation change.
fn publish_change(shared: &AccountShared) {
    let wakes = shared.change_wakes.lock().map_or_else(
        |_| Vec::new(),
        |wakes| wakes.iter().filter_map(Weak::upgrade).collect::<Vec<_>>(),
    );
    for wake in wakes {
        wake();
    }
}

fn resolve_authoritative_authentication(probe: Option<bool>, presentation: &AccountView) -> bool {
    probe.unwrap_or_else(|| account_view_authenticated(presentation))
}

fn account_view_authenticated(view: &AccountView) -> bool {
    matches!(
        view.state,
        AccountSessionState::Active | AccountSessionState::Offline
    )
}

fn apply_account_response(shared: &AccountShared, response: AccountResponse) {
    match response {
        AccountResponse::Authorized(authorization) => begin_browser_login(shared, authorization),
        AccountResponse::BrowserReopened => {
            shared.pending.store(false, Ordering::Release);
            clear_transient_account_error(shared);
            clear_login_action_error(shared);
            publish_change(shared);
        }
        AccountResponse::LoginActionFailed(error) => {
            shared.pending.store(false, Ordering::Release);
            set_login_action_error(shared, error);
            publish_change(shared);
        }
        AccountResponse::Status { view, seq, epoch } => {
            if !finish_status_fetch(shared, seq) || epoch != shared.epoch.load(Ordering::Acquire) {
                return;
            }
            apply_current_status(shared, view);
        }
        #[cfg(test)]
        AccountResponse::StatusFailed { seq, epoch, error } => {
            if !finish_status_fetch(shared, seq) || epoch != shared.epoch.load(Ordering::Acquire) {
                return;
            }
            // The transaction stays open: polling continues as the automatic
            // retry while Reopen and Cancel stay enabled. The error is
            // actionable and clears on the next good fetch.
            set_transient_account_error(shared, error);
            publish_change(shared);
        }
        AccountResponse::ProfileRefreshQueued { view, epoch } => {
            if epoch != shared.epoch.load(Ordering::Acquire) {
                return;
            }
            store_view(shared, view);
            if let Ok(mut until) = shared.profile_refresh_until.lock() {
                *until = Instant::now().checked_add(PROFILE_REFRESH_POLL_WINDOW);
            }
            rewind_status_poll(shared);
            publish_change(shared);
        }
        AccountResponse::Cancelled(view) => {
            apply_retired_account_view(shared, view);
            clear_transient_account_error(shared);
            clear_login_action_error(shared);
            publish_change(shared);
        }
        AccountResponse::SignedOut(view) => {
            apply_retired_account_view(shared, view);
            clear_account_error(shared);
            publish_change(shared);
        }
        AccountResponse::SignOutFailed { view, error } => {
            apply_retired_account_view(shared, view);
            set_sign_out_cleanup_error(shared, error);
            publish_change(shared);
        }
        AccountResponse::Failed(error) => {
            shared.pending.store(false, Ordering::Release);
            set_transient_account_error(shared, error);
            publish_change(shared);
        }
    }
}

fn finish_status_fetch(shared: &AccountShared, seq: u64) -> bool {
    if seq != shared.status_seq.load(Ordering::Acquire) {
        return false;
    }
    // Only this fetch may release its slot. Cancellation can still retire its view.
    shared.status_in_flight.store(false, Ordering::Release);
    true
}

fn apply_current_status(shared: &AccountShared, view: AccountView) {
    shared
        .initial_status_resolved
        .store(true, Ordering::Release);
    if !is_authorizing(&view) {
        shared.login_open.store(false, Ordering::Release);
        if let Ok(mut url) = shared.authorization_url.lock() {
            url.take();
        }
    }
    let authenticated = account_view_authenticated(&view);
    store_view(shared, view);
    if authenticated {
        clear_account_error(shared);
    } else {
        clear_transient_account_error(shared);
    }
    publish_change(shared);
}

fn begin_browser_login(shared: &AccountShared, authorization: LoginAuthorization) {
    // The engine holds the Authorizing view; the browser is open.
    // The URL is retained so a lost browser window can be reopened
    // without starting a second engine transaction. The transaction
    // opens at once and the next poll fetches immediately, so the
    // outcome reaches the UI instead of waiting on an idle interval.
    if let Ok(mut url) = shared.authorization_url.lock() {
        *url = Some(authorization.authorization_url);
    }
    shared.login_open.store(true, Ordering::Release);
    shared.pending.store(false, Ordering::Release);
    clear_transient_account_error(shared);
    clear_login_action_error(shared);
    rewind_status_poll(shared);
    publish_change(shared);
}

fn apply_retired_account_view(shared: &AccountShared, view: AccountView) {
    shared
        .initial_status_resolved
        .store(true, Ordering::Release);
    shared.pending.store(false, Ordering::Release);
    shared.login_open.store(false, Ordering::Release);
    if let Ok(mut url) = shared.authorization_url.lock() {
        url.take();
    }
    store_view(shared, view);
}

/// Replaces the presented view, rebuilding the avatar image only when the
/// runtime's photo changed. Runs on the poller thread, never the UI thread.
fn store_view(shared: &AccountShared, view: AccountView) {
    let Ok(mut current) = shared.view.lock() else {
        return;
    };
    let photo = match &view.photo {
        ProfilePhotoStatus::Loaded(photo) => Some(photo),
        ProfilePhotoStatus::Absent | ProfilePhotoStatus::Loading => None,
    };
    if let Ok(mut avatar) = shared.avatar.lock()
        && avatar.as_ref().map(|avatar| &avatar.photo) != photo
    {
        *avatar = photo.cloned().map(AccountAvatar::new);
    }
    *current = view;
}

fn account_error_snapshot(shared: &AccountShared) -> (Option<String>, bool) {
    shared.error.lock().map_or((None, false), |error| {
        let retry_sign_out = error
            .as_ref()
            .is_some_and(AccountError::is_sign_out_cleanup);
        let message = error.as_ref().map(|error| error.message().to_string());
        (message, retry_sign_out)
    })
}

fn clear_account_error(shared: &AccountShared) {
    if let Ok(mut error) = shared.error.lock() {
        error.take();
    }
}

fn clear_transient_account_error(shared: &AccountShared) {
    if let Ok(mut error) = shared.error.lock()
        && matches!(error.as_ref(), Some(AccountError::Transient(_)))
    {
        error.take();
    }
}

fn clear_login_action_error(shared: &AccountShared) {
    if let Ok(mut error) = shared.error.lock()
        && matches!(error.as_ref(), Some(AccountError::LoginAction(_)))
    {
        error.take();
    }
}

fn set_transient_account_error(shared: &AccountShared, message: String) {
    if let Ok(mut error) = shared.error.lock()
        && !matches!(
            error.as_ref(),
            Some(AccountError::LoginAction(_) | AccountError::SignOutCleanup(_))
        )
    {
        *error = Some(AccountError::Transient(message));
    }
}

fn set_login_action_error(shared: &AccountShared, message: String) {
    if let Ok(mut error) = shared.error.lock()
        && !error
            .as_ref()
            .is_some_and(AccountError::is_sign_out_cleanup)
    {
        *error = Some(AccountError::LoginAction(message));
    }
}

fn set_sign_out_cleanup_error(shared: &AccountShared, message: String) {
    if let Ok(mut error) = shared.error.lock() {
        *error = Some(AccountError::SignOutCleanup(message));
    }
}

/// Makes the next tick fetch immediately under any interval. Used when a
/// transaction opens or a profile refresh starts mid-cycle.
fn rewind_status_poll(shared: &AccountShared) {
    if let Ok(mut last) = shared.last_status_poll.lock() {
        *last = Instant::now()
            .checked_sub(IDLE_STATUS_POLL_INTERVAL)
            .unwrap_or_else(Instant::now);
    }
}

fn is_authorizing(view: &AccountView) -> bool {
    view.state == AccountSessionState::Authorizing
}

fn run_account_client_with(
    requests: &Receiver<AccountRequest>,
    results: &SyncSender<PollerEvent>,
    handle: impl Fn(AccountRequest) -> AccountResponse,
) {
    while let Ok(request) = requests.recv() {
        if results
            .send(PollerEvent::Response(Box::new(handle(request))))
            .is_err()
        {
            return;
        }
    }
}

fn handle_account_request(service: &AccountService, request: AccountRequest) -> AccountResponse {
    match request {
        AccountRequest::BeginLogin { generation } => match start_login(service, generation) {
            Ok(authorization) => AccountResponse::Authorized(authorization),
            Err(error) => AccountResponse::LoginActionFailed(error),
        },
        AccountRequest::ReopenBrowser { authorization_url } => {
            match open_login_browser_with(
                &authorization_url,
                aeris_platform_runtime::open_system_browser,
            ) {
                Ok(()) => AccountResponse::BrowserReopened,
                Err(error) => AccountResponse::LoginActionFailed(error),
            }
        }
        AccountRequest::CancelLogin { generation } => match cancel_login(service, generation) {
            Ok(view) => AccountResponse::Cancelled(view),
            Err(error) => AccountResponse::Failed(error),
        },
        AccountRequest::RefreshStatus { seq, epoch } => AccountResponse::Status {
            view: service.account_status(),
            seq,
            epoch,
        },
        AccountRequest::RefreshProfile { epoch } => AccountResponse::ProfileRefreshQueued {
            view: service.request_profile_refresh(),
            epoch,
        },
        AccountRequest::SignOut => match sign_out(service) {
            Ok(view) => AccountResponse::SignedOut(view),
            Err(error) => AccountResponse::SignOutFailed {
                view: service.account_status(),
                error,
            },
        },
    }
}

/// Signs out the shared account-runtime-owned session.
///
/// # Errors
///
/// Returns an error when the request fails or the reply is invalid.
pub fn sign_out(service: &AccountService) -> Result<AccountView, String> {
    service.sign_out()
}

#[cfg(test)]
mod tests {
    use super::{
        AccountRequest, AccountResponse, Cadence, DesktopAccount, MANAGE_PROFILE_URL,
        account_action_label, account_state_label, open_login_browser_with,
        resolve_authoritative_authentication, sanitized_plan_label, unavailable_menu_state,
    };
    use aeris_account_runtime::{
        AccountDetail, AccountSessionState, AccountView, ProfilePhoto, ProfilePhotoStatus,
    };
    use aeris_account_runtime::{AccountService, AccountServiceConfig};
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    };
    use std::time::Duration;
    use web_time::Instant;

    /// Scripted fake runtime behind an isolated desktop session. The worker
    /// thread drives it exactly like production: Begin opens the browser
    /// transaction, status polls serve the current fake view, and the test
    /// flips the view to simulate callback arrival, completion, or expiry.
    /// Handler for direct-apply tests: the worker never changes state on
    /// its own, so scripted replies arrive in test order.
    fn inert_engine(request: AccountRequest) -> AccountResponse {
        match request {
            AccountRequest::RefreshStatus { seq, epoch } => AccountResponse::StatusFailed {
                seq,
                epoch,
                error: "inert test engine".to_string(),
            },
            AccountRequest::ReopenBrowser { authorization_url } => {
                drop(authorization_url);
                AccountResponse::Failed("inert test engine".to_string())
            }
            _ => AccountResponse::Failed("inert test engine".to_string()),
        }
    }

    #[derive(Clone, Copy, Default)]
    enum FakeReopen {
        #[default]
        Success,
        Fail,
        Delay,
    }

    #[derive(Default)]
    struct FakeEngine {
        view: AccountView,
        begins: usize,
        begin_fails: bool,
        reopens: usize,
        reopen: FakeReopen,
        fail_status: bool,
        signed_out: AccountView,
    }

    impl FakeEngine {
        fn authorizing() -> AccountView {
            let mut view = view(AccountSessionState::Authorizing);
            view.detail = AccountDetail::WaitingForBrowserAuthorization;
            view
        }

        fn handle(&mut self, request: AccountRequest) -> AccountResponse {
            match request {
                AccountRequest::BeginLogin { generation } => {
                    self.begins += 1;
                    if self.begin_fails {
                        return AccountResponse::LoginActionFailed(
                            "fake engine is unreachable".to_string(),
                        );
                    }
                    self.view = Self::authorizing();
                    self.view.request_generation = generation;
                    AccountResponse::Authorized(super::LoginAuthorization {
                        request_generation: generation,
                        authorization_url: format!(
                            "https://auth.example.test/authorize?request={generation}"
                        ),
                        expires_unix_seconds: 1_800_000_003,
                    })
                }
                AccountRequest::ReopenBrowser { authorization_url } => {
                    drop(authorization_url);
                    self.reopens += 1;
                    match self.reopen {
                        FakeReopen::Success => AccountResponse::BrowserReopened,
                        FakeReopen::Fail => AccountResponse::LoginActionFailed(
                            "system browser could not be opened".to_string(),
                        ),
                        FakeReopen::Delay => {
                            std::thread::sleep(Duration::from_millis(100));
                            AccountResponse::BrowserReopened
                        }
                    }
                }
                AccountRequest::RefreshStatus { seq, epoch } => {
                    if self.fail_status {
                        return AccountResponse::StatusFailed {
                            seq,
                            epoch,
                            error: "fake status fetch failed".to_string(),
                        };
                    }
                    AccountResponse::Status {
                        view: self.view.clone(),
                        seq,
                        epoch,
                    }
                }
                AccountRequest::RefreshProfile { epoch } => AccountResponse::ProfileRefreshQueued {
                    view: self.view.clone(),
                    epoch,
                },
                AccountRequest::CancelLogin { .. } => {
                    self.view = self.signed_out.clone();
                    AccountResponse::Cancelled(self.view.clone())
                }
                AccountRequest::SignOut => {
                    self.view = self.signed_out.clone();
                    AccountResponse::SignedOut(self.view.clone())
                }
            }
        }

        fn complete_active(&mut self, name: &str, email: &str) {
            let mut view = view(AccountSessionState::Active);
            view.account_id = "acct_01".to_string();
            view.plan_id = "unlimited".to_string();
            view.display_name = name.to_string();
            view.email = email.to_string();
            view.photo_url = "https://auth.example.test/photo/ada.png".to_string();
            view.photo = ProfilePhotoStatus::Loaded(photo_fixture());
            self.view = view;
        }
    }

    /// Spawns one isolated session backed by a scripted fake runtime,
    /// returning the session plus the engine state for the test to drive.
    fn scripted_session() -> (DesktopAccount, Arc<Mutex<FakeEngine>>) {
        let engine = Arc::new(Mutex::new(FakeEngine {
            signed_out: view(AccountSessionState::SignedOut),
            ..FakeEngine::default()
        }));
        engine.lock().expect("engine locks").view = view(AccountSessionState::SignedOut);
        let worker = Arc::clone(&engine);
        let session = DesktopAccount::spawn_with(move |request| {
            worker.lock().expect("engine locks").handle(request)
        })
        .expect("isolated account session spawns");
        (session, engine)
    }

    /// Waits until the condition holds or the test times out. The worker
    /// round-trips in milliseconds; the timeout only fires on real stalls.
    fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if done() {
                return;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Rewinds the status clock and wakes the poller so it fetches at once
    /// instead of waiting out the authorizing interval.
    fn rewind_status(session: &DesktopAccount) {
        use super::STATUS_POLL_INTERVAL;

        *session
            .shared
            .last_status_poll
            .lock()
            .expect("status clock locks") = Instant::now()
            .checked_sub(STATUS_POLL_INTERVAL + Duration::from_secs(1))
            .expect("test clock rewinds");
        super::replan_poller(&session.shared);
    }

    /// A change wake that counts its calls, plus the handle that keeps it registered.
    fn counting_wake(session: &DesktopAccount) -> (Arc<AtomicUsize>, super::AccountChangeWake) {
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        let wake: super::AccountChangeWake = Arc::new(move || {
            counter.fetch_add(1, Ordering::AcqRel);
        });
        session
            .register_change_wake(&wake)
            .expect("change wake registers");
        (calls, wake)
    }

    fn view(state: AccountSessionState) -> AccountView {
        AccountView {
            state,
            account_id: String::new(),
            plan_id: String::new(),
            detail: AccountDetail::None,
            request_generation: 1,
            display_name: String::new(),
            email: String::new(),
            photo_url: String::new(),
            photo: ProfilePhotoStatus::Absent,
        }
    }

    fn photo_fixture() -> ProfilePhoto {
        ProfilePhoto::from_bytes(b"GIF89a\x01\0\x01\0".to_vec()).expect("photo fixture builds")
    }

    #[test]
    fn rollback_profile_refresh_skips_signed_out_and_queues_for_live_account() {
        let (session, engine) = scripted_session();
        wait_for("initial signed-out status", || {
            !session.verification_pending()
        });
        assert_eq!(session.request_profile_refresh_if_active(), Ok(false));

        engine.lock().expect("engine locks").view = view(AccountSessionState::Active);
        super::queue_status(&session.shared);
        wait_for("verified account status", || session.authenticated());
        assert_eq!(session.request_profile_refresh_if_active(), Ok(true));
        wait_for("profile refresh reply", || {
            session
                .shared
                .profile_refresh_until
                .lock()
                .expect("refresh window locks")
                .is_some()
        });
    }

    #[test]
    fn rollback_profile_refresh_distinguishes_retirement_from_full_queue() {
        use std::sync::mpsc;

        let (entered_tx, entered_rx) = mpsc::sync_channel(1);
        let (release_tx, release_rx) = mpsc::sync_channel(0);
        let session = DesktopAccount::spawn_with(move |request| {
            if matches!(request, AccountRequest::RefreshStatus { .. }) {
                entered_tx.send(()).expect("startup request entered worker");
                release_rx.recv().expect("test releases worker");
            }
            inert_engine(request)
        })
        .expect("isolated account session spawns");
        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("startup request blocks worker");
        let requests = &session.shared.requests;
        for _ in 0..2 {
            requests
                .try_send(AccountRequest::RefreshProfile { epoch: 0 })
                .expect("bounded account queue accepts control");
        }
        assert_eq!(
            session.request_profile_refresh_if_active(),
            Ok(false),
            "signed-out teardown needs no request even when the queue is full"
        );
        *session.shared.view.lock().expect("view locks") = view(AccountSessionState::Active);
        assert_eq!(
            session.request_profile_refresh_if_active(),
            Err("account profile refresh is already queued".to_string())
        );
        release_tx.send(()).expect("worker resumes");
    }

    #[test]
    fn only_a_validation_data_root_runs_without_sign_in() {
        assert!(super::sign_in_required_for(Some(
            &aeris_platform_runtime::DataRootMode::Production
        )));
        assert!(
            super::sign_in_required_for(None),
            "an unresolved data root fails closed"
        );
        assert!(!super::sign_in_required_for(Some(
            &aeris_platform_runtime::DataRootMode::Validation {
                root: std::env::temp_dir().join("aeris-validation-sign-in"),
            }
        )));
    }

    #[test]
    fn every_session_state_has_a_stable_label() {
        assert_eq!(
            account_state_label(AccountSessionState::SignedOut),
            "Signed out"
        );
        assert_eq!(
            account_state_label(AccountSessionState::Authorizing),
            "Waiting for browser sign-in"
        );
        assert_eq!(
            account_state_label(AccountSessionState::Active),
            "Signed in"
        );
        assert_eq!(
            account_state_label(AccountSessionState::Offline),
            "Signed in (offline)"
        );
        assert_eq!(
            account_state_label(AccountSessionState::ReauthenticationRequired),
            "Sign-in required"
        );
        assert_eq!(
            account_state_label(AccountSessionState::TerminalError),
            "Sign-in unavailable"
        );
    }

    #[test]
    fn action_labels_match_recovery_expectations() {
        assert_eq!(
            account_action_label(&view(AccountSessionState::SignedOut)),
            "Sign in"
        );
        assert_eq!(
            account_action_label(&view(AccountSessionState::Authorizing)),
            "Waiting for browser"
        );
        assert_eq!(
            account_action_label(&view(AccountSessionState::Active)),
            "Account"
        );
        assert_eq!(
            account_action_label(&view(AccountSessionState::Offline)),
            "Account"
        );
        assert_eq!(
            account_action_label(&view(AccountSessionState::ReauthenticationRequired)),
            "Sign in"
        );
    }

    #[test]
    fn plan_labels_stay_sanitized() {
        assert_eq!(sanitized_plan_label(""), "No plan");
        assert_eq!(sanitized_plan_label("unlimited"), "Unlimited");
        assert_eq!(sanitized_plan_label("pro"), "Unknown plan");
        assert_eq!(sanitized_plan_label("price_123"), "Unknown plan");
    }

    #[test]
    fn unavailable_menu_state_explains_validation_mode() {
        let menu = unavailable_menu_state();
        assert_eq!(menu.presentation.action, "Validation");
        assert_eq!(menu.presentation.state, "Validation (sign-in disabled)");
        assert!(!menu.sign_in_enabled);
        assert!(menu.error.is_none());
    }

    #[test]
    fn account_details_keep_the_runtime_english() {
        use aeris_account_runtime::AccountDetail;

        let cases = [
            AccountDetail::SignedOut,
            AccountDetail::RestoringSavedSignIn,
            AccountDetail::SignedInVerifyingSavedSession,
            AccountDetail::SignedIn,
            AccountDetail::SignedInOfflineReconnecting,
            AccountDetail::WaitingForBrowserAuthorization,
            AccountDetail::CompletingSignIn,
            AccountDetail::SignInCancelled,
            AccountDetail::SignInTimedOut,
            AccountDetail::SignInWorkerCouldNotStart,
            AccountDetail::AccountStateUnavailable,
            AccountDetail::CredentialStorageUnavailableSignInAgain,
            AccountDetail::CredentialStorageUnavailableRetrySignIn,
            AccountDetail::SavedSignInExpired,
            AccountDetail::SignInExpired,
            AccountDetail::SavedSignInRetireFailed,
            AccountDetail::SignInExpiredRetireFailed,
            AccountDetail::SignOutCleanupAttention,
            AccountDetail::SavedSignInCleanupUnavailable,
            AccountDetail::RestoreCouldNotStart,
            AccountDetail::SavedSignInUnverifiedConnection,
            AccountDetail::SavedSignInUnverified,
        ];
        for detail in cases {
            assert_eq!(super::account_detail_text(&detail), detail.english());
        }
        assert_eq!(super::account_detail_text(&AccountDetail::None), "");
        assert_eq!(
            super::account_detail_text(&AccountDetail::Failure("redacted failure".to_string())),
            "redacted failure"
        );
    }
    #[test]
    fn signed_out_hides_identity_but_errors_and_recovery_show() {
        use super::{AccountMenuState, AccountPresentation};

        let presentation = |session: AccountSessionState| AccountPresentation {
            action: super::account_action_label(&AccountView {
                state: session,
                ..super::signed_out_view()
            }),
            state: super::account_state_label(session),
            plan: "No plan",
            session: Some(session),
            detail: String::new(),
            account_id: String::new(),
            display_name: String::new(),
            email: String::new(),
            avatar: None,
            pending: false,
        };
        // Plain signed out: only the Sign in row (plus any error) renders.
        let signed_out = AccountMenuState {
            presentation: presentation(AccountSessionState::SignedOut),
            error: None,
            retry_sign_out: false,
            sign_in_enabled: true,
        };
        assert!(signed_out.hides_identity());
        assert!(!signed_out.signed_in());
        assert!(!signed_out.authorizing());
        // Signed out with an error still hides identity metadata; the error
        // row carries the actionable message.
        let failed = AccountMenuState {
            presentation: presentation(AccountSessionState::SignedOut),
            error: Some("account request timed out; try again".to_string()),
            retry_sign_out: false,
            sign_in_enabled: true,
        };
        assert!(failed.hides_identity());
        // Every other state names itself: unavailable engine, browser wait,
        // recovery states, and authenticated sessions all show the header.
        for session in [
            AccountSessionState::TerminalError,
            AccountSessionState::Authorizing,
            AccountSessionState::ReauthenticationRequired,
            AccountSessionState::Active,
            AccountSessionState::Offline,
        ] {
            let menu = AccountMenuState {
                presentation: presentation(session),
                error: None,
                retry_sign_out: false,
                sign_in_enabled: true,
            };
            assert!(
                !menu.hides_identity(),
                "state must stay visible: {session:?}"
            );
        }
    }

    #[test]
    fn initials_fall_back_from_name_to_email_to_placeholder() {
        use super::profile_initials;

        assert_eq!(profile_initials("Ada Trader", "ada@example.com"), "AT");
        assert_eq!(profile_initials("Ada", "ada@example.com"), "A");
        assert_eq!(profile_initials("  ada   trader  ", "x@y.z"), "AT");
        assert_eq!(profile_initials("", "ada@example.com"), "AD");
        assert_eq!(profile_initials("", "b.o.b@example.com"), "BO");
        assert_eq!(profile_initials("", ""), "A");
        assert_eq!(profile_initials("123 456", ""), "14");
        // Initials never come back empty: the avatar always has content
        // when the photo is absent or fails to load.
        for (name, email) in [("", ""), (" - ", ""), ("", "@")] {
            assert_ne!(profile_initials(name, email), "");
        }
    }

    #[test]
    fn a_loading_photo_polls_on_the_profile_cadence() {
        use super::{
            IDLE_STATUS_POLL_INTERVAL, PROFILE_REFRESH_POLL_INTERVAL, status_poll_interval,
        };

        let session = DesktopAccount::spawn_with(inert_engine).expect("isolated session spawns");
        session
            .shared
            .initial_status_resolved
            .store(true, Ordering::Release);
        let mut active = view(AccountSessionState::Active);
        *session.shared.view.lock().expect("desktop view locks") = active.clone();
        assert_eq!(
            status_poll_interval(&session.shared),
            IDLE_STATUS_POLL_INTERVAL
        );
        active.photo = ProfilePhotoStatus::Loading;
        *session.shared.view.lock().expect("desktop view locks") = active;
        assert_eq!(
            status_poll_interval(&session.shared),
            PROFILE_REFRESH_POLL_INTERVAL
        );
    }

    #[test]
    fn the_avatar_image_is_built_once_per_runtime_photo() {
        use super::store_view;

        let session = DesktopAccount::spawn_with(inert_engine).expect("isolated session spawns");
        let mut active = view(AccountSessionState::Active);
        active.photo = ProfilePhotoStatus::Loaded(photo_fixture());
        store_view(&session.shared, active.clone());
        let first = session.presentation().avatar.expect("loaded photo shows");
        assert_eq!(first.image().format, gpui::ImageFormat::Gif);
        assert_eq!(first.image().bytes, photo_fixture().bytes());
        store_view(&session.shared, active.clone());
        let second = session
            .presentation()
            .avatar
            .expect("loaded photo still shows");
        assert!(Arc::ptr_eq(&first.image(), &second.image()));
        active.photo = ProfilePhotoStatus::Loading;
        store_view(&session.shared, active);
        assert!(session.presentation().avatar.is_none());
    }

    #[test]
    fn manage_profile_opens_the_website_account_hub() {
        assert_eq!(MANAGE_PROFILE_URL, "https://aeristerminal.com/account/");
    }

    #[test]
    fn initial_browser_launch_failure_is_actionable_and_redacted() {
        let error = open_login_browser_with(
            "https://auth.example.test/api/auth/oauth2/authorize?request=1",
            |_| Err("raw launcher failure detail".to_string()),
        )
        .expect_err("launcher failure must reach the account worker");
        assert_eq!(error, "system browser could not be opened");
        assert!(!error.contains("raw launcher"));
    }

    #[test]
    fn status_profile_propagates_to_presentation_and_clears() {
        use super::{AccountResponse, apply_account_response};
        use std::sync::atomic::Ordering;

        // The startup fetch owns seq 1/epoch 0; the inert worker only ever
        // reports failure, so scripted replies arrive in test order.
        let session = DesktopAccount::spawn_with(inert_engine).expect("isolated session spawns");
        assert_eq!(session.shared.status_seq.load(Ordering::Acquire), 1);
        let mut active = view(AccountSessionState::Active);
        active.account_id = "acct_01".to_string();
        active.plan_id = "unlimited".to_string();
        active.display_name = "Ada Trader".to_string();
        active.email = "ada@example.com".to_string();
        active.photo_url = "https://auth.example.test/photo/ada.png".to_string();
        active.photo = ProfilePhotoStatus::Loaded(photo_fixture());
        apply_account_response(
            &session.shared,
            AccountResponse::Status {
                view: active,
                seq: 1,
                epoch: 0,
            },
        );
        let presentation = session.presentation();
        assert_eq!(presentation.action, "Account");
        assert_eq!(presentation.display_name, "Ada Trader");
        assert_eq!(presentation.email, "ada@example.com");
        assert!(presentation.avatar.is_some());
        // Sign-out status wipes the profile: no stale identity survives.
        apply_account_response(
            &session.shared,
            AccountResponse::SignedOut(view(AccountSessionState::SignedOut)),
        );
        let signed_out = session.presentation();
        assert_eq!(signed_out.display_name, "");
        assert_eq!(signed_out.email, "");
        assert!(signed_out.avatar.is_none());
    }

    #[test]
    fn failed_durable_sign_out_clears_identity_but_preserves_error() {
        use super::{AccountResponse, apply_account_response};

        let session = DesktopAccount::spawn_with(inert_engine).expect("isolated session spawns");
        let mut active = view(AccountSessionState::Active);
        active.account_id = "acct_01".to_string();
        active.plan_id = "unlimited".to_string();
        active.display_name = "Ada Trader".to_string();
        active.email = "ada@example.com".to_string();
        apply_account_response(
            &session.shared,
            AccountResponse::Status {
                view: active,
                seq: 1,
                epoch: 0,
            },
        );

        let mut signed_out = view(AccountSessionState::SignedOut);
        signed_out.detail = AccountDetail::SignOutCleanupAttention;
        apply_account_response(
            &session.shared,
            AccountResponse::SignOutFailed {
                view: signed_out,
                error: "sign-out could not remove saved credentials; retry sign-out".to_string(),
            },
        );

        let presentation = session.presentation();
        assert_eq!(presentation.action, "Sign in");
        assert_eq!(presentation.display_name, "");
        assert_eq!(presentation.email, "");
        assert!(presentation.avatar.is_none());
        assert_eq!(
            session.error().as_deref(),
            Some("sign-out could not remove saved credentials; retry sign-out")
        );
        assert!(session.menu_state().retry_sign_out);
        assert!(!presentation.pending);
    }

    #[test]
    fn durable_sign_out_failure_survives_status_poll_until_cleanup_succeeds() {
        use super::{AccountResponse, apply_account_response};

        let session = DesktopAccount::spawn_with(inert_engine).expect("isolated session spawns");
        wait_for("startup status settles", || session.error().is_some());
        let (wakes, _registration) = counting_wake(&session);
        apply_account_response(
            &session.shared,
            AccountResponse::SignOutFailed {
                view: view(AccountSessionState::SignedOut),
                error: "sign-out could not remove saved credentials; retry sign-out".to_string(),
            },
        );
        assert_eq!(
            wakes.load(Ordering::Acquire),
            1,
            "retired view and cleanup error publish as one change"
        );

        apply_account_response(
            &session.shared,
            AccountResponse::Status {
                view: view(AccountSessionState::SignedOut),
                seq: 1,
                epoch: 0,
            },
        );
        assert_eq!(
            session.error().as_deref(),
            Some("sign-out could not remove saved credentials; retry sign-out")
        );
        assert!(session.menu_state().retry_sign_out);

        apply_account_response(
            &session.shared,
            AccountResponse::StatusFailed {
                seq: 1,
                epoch: 0,
                error: "status unavailable".to_string(),
            },
        );
        assert_eq!(
            session.error().as_deref(),
            Some("sign-out could not remove saved credentials; retry sign-out")
        );

        let before_success = wakes.load(Ordering::Acquire);
        apply_account_response(
            &session.shared,
            AccountResponse::SignedOut(view(AccountSessionState::SignedOut)),
        );
        assert_eq!(
            wakes.load(Ordering::Acquire),
            before_success + 1,
            "successful retry clears the sticky error in the same change"
        );
        assert!(session.error().is_none());
        assert!(!session.menu_state().retry_sign_out);
    }

    #[test]
    fn verified_new_session_supersedes_sign_out_cleanup_error() {
        use super::{AccountResponse, apply_account_response};

        let session = DesktopAccount::spawn_with(inert_engine).expect("isolated session spawns");
        apply_account_response(
            &session.shared,
            AccountResponse::SignOutFailed {
                view: view(AccountSessionState::SignedOut),
                error: "sign-out could not remove saved credentials; retry sign-out".to_string(),
            },
        );
        let mut active = view(AccountSessionState::Active);
        active.account_id = "acct_02".to_string();
        active.plan_id = "unlimited".to_string();
        apply_account_response(
            &session.shared,
            AccountResponse::Status {
                view: active,
                seq: 1,
                epoch: 0,
            },
        );

        assert!(session.authenticated());
        assert!(session.error().is_none());
        assert!(!session.menu_state().retry_sign_out);
    }

    #[test]
    fn authoritative_runtime_authentication_overrides_stale_desktop_view() {
        let runtime = AccountService::new(
            AccountServiceConfig::try_new(
                "https://cognito-idp.us-east-1.amazonaws.com/us-east-1_fixture",
                "https://auth.aeris.test",
                "desktop-test",
            )
            .expect("test account config builds"),
        );
        let session =
            DesktopAccount::spawn_with_runtime(inert_engine, Some(runtime), Cadence::OnEvents)
                .expect("isolated session spawns");
        *session.shared.view.lock().expect("desktop view locks") =
            view(AccountSessionState::Active);

        assert_eq!(
            session
                .shared
                .view
                .lock()
                .expect("desktop view locks")
                .state,
            AccountSessionState::Active,
            "the regression requires a deliberately stale authorized presentation"
        );
        assert!(
            !session.authenticated(),
            "hard authorization must use the current in-process runtime, not the 30s presentation cache"
        );
    }

    #[test]
    fn busy_authoritative_runtime_retains_only_the_last_verified_authentication() {
        let active = view(AccountSessionState::Active);
        let signed_out = view(AccountSessionState::SignedOut);
        assert!(resolve_authoritative_authentication(None, &active));
        assert!(!resolve_authoritative_authentication(Some(false), &active));
        assert!(
            !resolve_authoritative_authentication(None, &signed_out),
            "a busy runtime may reuse only the desktop's existing presentation snapshot"
        );
        assert!(resolve_authoritative_authentication(
            Some(true),
            &signed_out
        ));
    }

    /// A session over the production request handler without startup
    /// restore, which would read the native vault.
    fn unrestored_runtime_session() -> DesktopAccount {
        let service = AccountService::new(AccountServiceConfig::production());
        let handler = service.clone();
        DesktopAccount::spawn_with_runtime(
            move |request| super::handle_account_request(&handler, request),
            Some(service),
            Cadence::OnEvents,
        )
        .expect("account session spawns")
    }

    #[test]
    fn runtime_session_starts_signed_out() {
        // Only synchronous local state is asserted here: worker replies race
        // the test thread and are covered by the scripted sessions below.
        let session = unrestored_runtime_session();
        let presentation = session.presentation();
        assert_eq!(presentation.action, "Sign in");
        assert!(!presentation.pending);
        let menu = session.menu_state();
        assert_eq!(menu.presentation.action, "Sign in");
    }

    #[test]
    fn account_sessions_are_isolated_by_injected_service() {
        let first = unrestored_runtime_session();
        let second = unrestored_runtime_session();
        assert!(!Arc::ptr_eq(&first.shared, &second.shared));
        assert!(Arc::ptr_eq(&first.shared, &first.clone().shared));
    }

    #[test]
    fn failed_startup_status_remains_in_verification_state() {
        let session = DesktopAccount::spawn_with(inert_engine).expect("isolated session spawns");
        wait_for("startup status failure", || session.error().is_some());
        assert!(session.verification_pending());
    }

    #[test]
    fn startup_restore_stays_in_verification_until_engine_resolves_it() {
        use super::{AccountResponse, apply_account_response};
        let session = DesktopAccount::spawn_with(inert_engine).expect("session");
        let mut restoring = view(AccountSessionState::Authorizing);
        restoring.request_generation = 0;
        apply_account_response(
            &session.shared,
            AccountResponse::Status {
                view: restoring,
                seq: 1,
                epoch: 0,
            },
        );
        assert!(session.verification_pending());
        assert!(!session.authenticated());
        apply_account_response(
            &session.shared,
            AccountResponse::Status {
                view: view(AccountSessionState::Active),
                seq: 1,
                epoch: 0,
            },
        );
        assert!(!session.verification_pending());
        assert!(session.authenticated());
        apply_account_response(
            &session.shared,
            AccountResponse::Status {
                view: view(AccountSessionState::Authorizing),
                seq: 1,
                epoch: 0,
            },
        );
        assert!(
            !session.verification_pending(),
            "interactive login has its own presentation"
        );
    }

    #[test]
    fn generations_seed_from_the_wall_clock_for_runtime_fencing() {
        use super::unix_millis;
        use std::sync::atomic::Ordering;

        // A fresh process must supersede generations from a previous process
        // lifetime: persisted account material outlives desktop restarts, and a
        // counter restarted at zero would read as retired.
        assert!(unix_millis() > 0);
        let session = DesktopAccount::spawn_with(inert_engine).expect("isolated session spawns");
        assert!(session.shared.generation.load(Ordering::Acquire) > 0);
    }

    #[test]
    fn browser_reopen_uses_only_the_retained_authorization_url() {
        use super::{AccountResponse, LoginAuthorization, apply_account_response};

        let session = DesktopAccount::spawn_with(inert_engine).expect("isolated session spawns");
        // No transaction yet: nothing to reopen.
        assert!(session.reopen_browser().is_err());
        let authorization = LoginAuthorization {
            request_generation: 3,
            authorization_url: "https://auth.example.test/authorize?request=3".to_string(),
            expires_unix_seconds: 1_800_000_003,
        };
        apply_account_response(&session.shared, AccountResponse::Authorized(authorization));
        let stored = session
            .shared
            .authorization_url
            .lock()
            .expect("url slot locks")
            .clone();
        assert_eq!(
            stored.as_deref(),
            Some("https://auth.example.test/authorize?request=3")
        );
    }

    #[test]
    fn browser_reopen_failure_surfaces_and_retry_clears_it() {
        let (session, engine) = scripted_session();
        session.request_sign_in().expect("sign-in queues");
        wait_for("transaction open", || {
            session.shared.login_open.load(Ordering::Acquire)
        });
        engine.lock().expect("engine locks").reopen = FakeReopen::Fail;

        session.reopen_browser().expect("reopen queues");
        wait_for("reopen failure", || session.error().is_some());
        assert_eq!(
            session.error().as_deref(),
            Some("system browser could not be opened")
        );
        assert!(session.shared.login_open.load(Ordering::Acquire));
        assert!(!session.shared.pending.load(Ordering::Acquire));

        engine.lock().expect("engine locks").reopen = FakeReopen::Success;
        session.reopen_browser().expect("retry queues");
        wait_for("reopen recovery", || session.error().is_none());
        assert_eq!(engine.lock().expect("engine locks").reopens, 2);
    }

    #[test]
    fn repeated_browser_reopen_clicks_collapse_to_one_bounded_worker_request() {
        let (session, engine) = scripted_session();
        session.request_sign_in().expect("sign-in queues");
        wait_for("transaction open", || {
            session.shared.login_open.load(Ordering::Acquire)
        });
        engine.lock().expect("engine locks").reopen = FakeReopen::Delay;

        session.reopen_browser().expect("first reopen queues");
        session
            .reopen_browser()
            .expect("second reopen collapses while the first is pending");
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(engine.lock().expect("engine locks").reopens, 1);
    }

    #[test]
    fn full_sign_in_sequence_reaches_verified_profile() {
        use std::sync::atomic::Ordering;

        // Click, browser confirmation, callback, engine completion, profile
        // update: the exact production order through the worker thread.
        let (session, engine) = scripted_session();
        session.request_sign_in().expect("sign-in queues");
        // The transaction opens and polling starts at once: pending clears
        // while the browser holds the transaction, so Reopen and Cancel
        // stay enabled instead of sticking disabled.
        wait_for("transaction open", || {
            session.shared.login_open.load(Ordering::Acquire)
        });
        assert!(!session.shared.pending.load(Ordering::Acquire));
        assert!(
            session
                .shared
                .authorization_url
                .lock()
                .expect("url slot locks")
                .is_some()
        );
        wait_for("authorizing view", || {
            session.presentation().action == "Waiting for browser"
        });
        // The browser callback completes inside the account runtime.
        engine
            .lock()
            .expect("engine locks")
            .complete_active("Ada Trader", "ada@example.com");
        rewind_status(&session);
        wait_for("active profile", || {
            session.presentation().action == "Account"
        });
        let presentation = session.presentation();
        assert_eq!(presentation.display_name, "Ada Trader");
        assert_eq!(presentation.email, "ada@example.com");
        assert!(presentation.avatar.is_some());
        assert!(session.error().is_none());
        // Terminal state closes the transaction and drops the URL.
        assert!(!session.shared.login_open.load(Ordering::Acquire));
        assert!(
            session
                .shared
                .authorization_url
                .lock()
                .expect("url slot locks")
                .is_none()
        );
    }

    #[test]
    fn immediate_callback_completion_wins_cleanly() {
        use std::sync::atomic::Ordering;

        // The callback lands before the first status fetch: completion must
        // still resolve instead of stranding pending state.
        let (session, engine) = scripted_session();
        session.request_sign_in().expect("sign-in queues");
        wait_for("transaction open", || {
            session.shared.login_open.load(Ordering::Acquire)
        });
        engine
            .lock()
            .expect("engine locks")
            .complete_active("Ada Trader", "ada@example.com");
        rewind_status(&session);
        wait_for("active profile", || {
            session.presentation().action == "Account"
        });
        assert!(!session.shared.pending.load(Ordering::Acquire));
        assert!(session.error().is_none());
        assert_eq!(session.presentation().display_name, "Ada Trader");
    }

    #[test]
    fn cancel_during_authorizing_resolves_signed_out() {
        use std::sync::atomic::Ordering;

        let (session, _) = scripted_session();
        session.request_sign_in().expect("sign-in queues");
        wait_for("authorizing view", || {
            session.presentation().action == "Waiting for browser"
        });
        session.request_cancel().expect("cancel queues");
        wait_for("cancelled", || {
            !session.shared.login_open.load(Ordering::Acquire)
                && session.presentation().action == "Sign in"
        });
        assert!(!session.shared.pending.load(Ordering::Acquire));
        assert!(session.error().is_none());
    }

    #[test]
    fn repeated_sign_in_clicks_start_one_transaction() {
        use std::sync::atomic::Ordering;

        let (session, engine) = scripted_session();
        session.request_sign_in().expect("first click queues");
        session.request_sign_in().expect("second click collapses");
        session.request_sign_in().expect("third click collapses");
        wait_for("transaction open", || {
            session.shared.login_open.load(Ordering::Acquire)
        });
        // One BeginLogin reached the engine despite three clicks; the
        // follow-ups collapsed into the in-flight request.
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(engine.lock().expect("engine locks").begins, 1);
    }

    #[test]
    fn dead_engine_reports_actionable_error_with_retry() {
        use std::sync::atomic::Ordering;

        let (session, engine) = scripted_session();
        engine.lock().expect("engine locks").begin_fails = true;
        session.request_sign_in().expect("sign-in queues");
        // The failure resolves to an error with retry enabled, never a
        // stuck disabled button.
        wait_for("failure surfaces", || session.error().is_some());
        assert!(!session.shared.pending.load(Ordering::Acquire));
        assert!(!session.shared.login_open.load(Ordering::Acquire));
        // Recovery: the retry starts a fresh generation.
        engine.lock().expect("engine locks").begin_fails = false;
        session.request_sign_in().expect("retry queues");
        wait_for("retry opens", || {
            session.shared.login_open.load(Ordering::Acquire)
        });
        assert_eq!(engine.lock().expect("engine locks").begins, 2);
        assert!(session.error().is_none());
    }

    #[test]
    fn stale_status_replies_cannot_overwrite_current_state() {
        use super::apply_account_response;
        use std::sync::atomic::Ordering;

        let (session, _) = scripted_session();
        session.request_sign_in().expect("sign-in queues");
        wait_for("authorizing view", || {
            session.presentation().action == "Waiting for browser"
        });
        // A superseded sequence number drops without touching the slot.
        let bogus = view(AccountSessionState::Active);
        apply_account_response(
            &session.shared,
            AccountResponse::Status {
                view: bogus,
                seq: 999_999,
                epoch: 0,
            },
        );
        assert_eq!(session.presentation().action, "Waiting for browser");
        // A current-sequence reply from a retired epoch (cancelled,
        // retried, or signed out since) drops without touching state.
        let seq = session.shared.status_seq.load(Ordering::Acquire);
        let mut active = view(AccountSessionState::Active);
        active.display_name = "Mallory".to_string();
        apply_account_response(
            &session.shared,
            AccountResponse::Status {
                view: active,
                seq,
                epoch: 0,
            },
        );
        assert_eq!(session.presentation().action, "Waiting for browser");
        assert_eq!(session.presentation().display_name, "");
    }

    #[test]
    fn status_failure_keeps_polling_and_clears_on_recovery() {
        let (session, engine) = scripted_session();
        session.request_sign_in().expect("sign-in queues");
        wait_for("authorizing view", || {
            session.presentation().action == "Waiting for browser"
        });
        // Failing fetches surface an actionable error while the
        // transaction stays open: polling is the automatic retry and
        // Reopen/Cancel stay enabled throughout.
        engine.lock().expect("engine locks").fail_status = true;
        rewind_status(&session);
        wait_for("fetch error surfaces", || session.error().is_some());
        assert!(
            session
                .shared
                .login_open
                .load(std::sync::atomic::Ordering::Acquire)
        );
        engine.lock().expect("engine locks").fail_status = false;
        rewind_status(&session);
        wait_for("error clears", || session.error().is_none());
        assert_eq!(session.presentation().action, "Waiting for browser");
    }

    #[test]
    fn sign_out_clears_profile_and_allows_account_switch() {
        let (session, engine) = scripted_session();
        session.request_sign_in().expect("sign-in queues");
        wait_for("authorizing view", || {
            session.presentation().action == "Waiting for browser"
        });
        engine
            .lock()
            .expect("engine locks")
            .complete_active("Ada Trader", "ada@example.com");
        rewind_status(&session);
        wait_for("active profile", || {
            session.presentation().action == "Account"
        });
        session.request_sign_out().expect("sign-out queues");
        wait_for("signed out", || session.presentation().action == "Sign in");
        let cleared = session.presentation();
        assert_eq!(cleared.display_name, "");
        assert_eq!(cleared.email, "");
        assert!(cleared.avatar.is_none());
        // A second user signs in on a fresh generation with no carryover.
        session.request_sign_in().expect("second sign-in queues");
        wait_for("authorizing again", || {
            session.presentation().action == "Waiting for browser"
        });
        engine
            .lock()
            .expect("engine locks")
            .complete_active("Bobgnome", "bob@example.com");
        rewind_status(&session);
        wait_for("switched profile", || {
            session.presentation().display_name == "Bobgnome"
        });
        assert_eq!(session.presentation().email, "bob@example.com");
    }

    #[test]
    fn restart_restores_active_session_from_first_status() {
        // A fresh desktop presentation against an already signed-in account runtime
        // learns the session from its startup fetch: no click needed.
        let engine = Arc::new(Mutex::new(FakeEngine {
            signed_out: view(AccountSessionState::SignedOut),
            ..FakeEngine::default()
        }));
        engine
            .lock()
            .expect("engine locks")
            .complete_active("Ada Trader", "ada@example.com");
        let worker = Arc::clone(&engine);
        let session = DesktopAccount::spawn_with(move |request| {
            worker.lock().expect("engine locks").handle(request)
        })
        .expect("isolated session spawns");
        wait_for("restored session", || {
            session.presentation().action == "Account"
        });
        assert!(!session.verification_pending());
        assert_eq!(session.presentation().display_name, "Ada Trader");
    }

    #[test]
    fn offline_session_keeps_the_platform_open() {
        let mut offline = view(AccountSessionState::Offline);
        offline.account_id = "acct_01".to_string();
        offline.plan_id = "unlimited".to_string();
        // Install the cached view before the startup status request. Rewinding
        // the clock after spawn races that request and the idle polling interval.
        let engine = Arc::new(Mutex::new(FakeEngine {
            view: offline,
            signed_out: view(AccountSessionState::SignedOut),
            ..FakeEngine::default()
        }));
        let worker = Arc::clone(&engine);
        let session = DesktopAccount::spawn_with(move |request| {
            worker.lock().expect("engine locks").handle(request)
        })
        .expect("isolated session spawns");
        wait_for("offline session", || {
            session.presentation().state == account_state_label(AccountSessionState::Offline)
        });

        assert!(session.authenticated());
    }

    #[test]
    fn stuck_requests_time_out_instead_of_blocking_forever() {
        use super::REQUEST_TIMEOUT;
        use std::sync::atomic::Ordering;
        use std::time::Duration;
        use web_time::Instant;

        let session = DesktopAccount::spawn_with(inert_engine).expect("isolated session spawns");
        session.shared.pending.store(true, Ordering::Release);
        *session
            .shared
            .request_at
            .lock()
            .expect("request clock locks") = Instant::now()
            .checked_sub(REQUEST_TIMEOUT + Duration::from_secs(1))
            .expect("test clock rewinds");
        let (wakes, _registration) = counting_wake(&session);
        super::tick(&session.shared);
        assert!(wakes.load(Ordering::Acquire) >= 1);
        assert!(!session.shared.pending.load(Ordering::Acquire));
        assert_eq!(
            session.error().as_deref(),
            Some("account request timed out; try again")
        );
    }

    #[test]
    fn paced_session_fetches_and_wakes_without_any_caller_polling() {
        let engine = Arc::new(Mutex::new(FakeEngine {
            view: view(AccountSessionState::SignedOut),
            signed_out: view(AccountSessionState::SignedOut),
            ..FakeEngine::default()
        }));
        let worker = Arc::clone(&engine);
        let session = DesktopAccount::spawn_with_runtime(
            move |request| worker.lock().expect("engine locks").handle(request),
            None,
            Cadence::Paced,
        )
        .expect("paced session spawns");
        let (wakes, _registration) = counting_wake(&session);
        session.request_sign_in().expect("sign-in queues");
        wait_for("authorizing view", || {
            session.presentation().action == "Waiting for browser"
        });
        let before_completion = wakes.load(Ordering::Acquire);
        assert!(before_completion >= 1);
        // No rewind and no caller tick: the open transaction's own cadence
        // must fetch the completed sign-in.
        engine
            .lock()
            .expect("engine locks")
            .complete_active("Ada Trader", "ada@example.com");
        wait_for("active profile through the paced fetch", || {
            session.presentation().action == "Account"
        });
        assert!(wakes.load(Ordering::Acquire) > before_completion);
    }

    #[test]
    fn change_wakes_are_bounded_and_dropping_one_unregisters_it() {
        use super::{AccountChangeWake, MAXIMUM_CHANGE_WAKES, publish_change};

        let session = DesktopAccount::spawn_with(inert_engine).expect("isolated session spawns");
        wait_for("startup status settles", || session.error().is_some());
        let (dropped_calls, dropped) = counting_wake(&session);
        drop(dropped);
        let live = (1..MAXIMUM_CHANGE_WAKES)
            .map(|_| counting_wake(&session))
            .collect::<Vec<_>>();
        let (last_calls, _last) = counting_wake(&session);
        let refused: AccountChangeWake = Arc::new(|| {});
        assert!(
            session.register_change_wake(&refused).is_err(),
            "a full set of live wakes refuses another"
        );

        publish_change(&session.shared);
        assert_eq!(dropped_calls.load(Ordering::Acquire), 0);
        assert_eq!(last_calls.load(Ordering::Acquire), 1);
        assert!(
            live.iter()
                .all(|(calls, _)| calls.load(Ordering::Acquire) == 1)
        );
    }
}
