//! In-process account runtime for the native desktop application.
//!
//! Account authentication is a background service inside the desktop process.
//! It deliberately has no secondary local transport, process supervisor, or
//! secondary-engine lifecycle.

pub(crate) type AccountOpResult<T = ()> = Result<T, String>;

#[cfg(not(target_family = "wasm"))]
mod account_service;
#[cfg(target_family = "wasm")]
mod web_account_service;
#[cfg(target_family = "wasm")]
use web_account_service as account_service;
mod community_scripts;
mod model;
mod view;

pub use account_service::{
    AccountRefreshQuiesce, AccountRestoreReadiness, AccountService, AccountServiceConfig,
    SessionAuthError,
};
pub use community_scripts::{
    CheckUpdatesItem, CloudScriptBundle, CloudScriptSummary, CloudScriptUpdate,
    CommunityScriptsClient, CommunityScriptsConfig, CommunityScriptsError,
    DEFAULT_COMMUNITY_SCRIPTS_API_URL, PublishScriptRequest, PublishVersionRequest,
    verify_bundle_integrity,
};
pub use view::{
    AccountDetail, AccountSessionState, AccountView, LoginAuthorization, ProfilePhoto,
    ProfilePhotoFormat, ProfilePhotoStatus,
};
