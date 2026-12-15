//! Capability-oriented operating-system boundary for native clients and ingest hosts.
//!
//! Consumers depend on capabilities rather than branching on operating-system names.

pub mod browser;
mod capability;
mod credential_vault;
pub mod data_root;
#[cfg(not(target_family = "wasm"))]
mod diagnostics_uploader;
mod dns;
mod durable_container;
mod file_manager;
#[cfg(not(target_family = "wasm"))]
mod http_client;
#[cfg(any(test, feature = "live-gates"))]
mod live_market_gate;
#[cfg(not(target_family = "wasm"))]
mod market_socket;
mod network_notifications;
mod power_notifications;
mod user_notifications;
#[cfg(target_family = "wasm")]
mod web_diagnostics_uploader;
#[cfg(target_family = "wasm")]
mod web_http_client;
#[cfg(target_family = "wasm")]
mod web_market_socket;
#[cfg(target_family = "wasm")]
mod web_timer;

pub use aeris_platform_sys::folders::downloads_directory;
pub use aeris_platform_sys::fs;
pub use aeris_platform_sys::fs::replace_file as replace_file_atomically;
pub use aeris_platform_sys::process;
#[cfg(target_os = "windows")]
pub use aeris_platform_sys::session::{
    NativeSessionShutdownGuard, NativeSessionShutdownPermit, SessionShutdownError,
};
#[cfg(target_os = "windows")]
pub use aeris_platform_sys::trust;
pub use aeris_platform_sys::ui::{confirm_message_box, message_box};
pub use browser::{MAXIMUM_AUTHORIZATION_URL_BYTES, open_system_browser};
pub use capability::CapabilityAvailability;
pub use credential_vault::{
    CredentialVault, MAX_SECRET_BYTES, NativeCredentialVault, NativeCredentialVaultError,
};
pub use data_root::{
    DataRoot, DataRootError, DataRootMode, InstalledAppSideEffect, InstanceLock,
    ParsedDataRootArguments, active_data_root, initialize_data_root,
    migrate_legacy_native_data_root, native_data_root, parse_data_root_arguments,
};
#[cfg(not(target_family = "wasm"))]
pub use diagnostics_uploader::{
    DEFAULT_DIAGNOSTICS_ENDPOINT, DiagnosticsUploaderConfig, DiagnosticsUploaderGuard,
    start_diagnostics_uploader,
};
pub use dns::resolve_addresses;
pub use durable_container::{
    DURABLE_CONTAINER_MAGIC, DURABLE_CONTAINER_VERSION, DurableCandidate, DurableContainer,
    DurableFormat, DurableLoad, DurableNewerVersion, DurableRejection, DurableSource,
    MAXIMUM_QUARANTINED_COPIES,
};
pub use file_manager::{open_file_in_default_app, reveal_in_file_manager};
#[cfg(not(target_family = "wasm"))]
pub use http_client::{CancellableHttpClient, HttpAgent, HttpClientError};
#[cfg(any(test, feature = "live-gates"))]
pub use live_market_gate::{
    LIVE_MARKET_GATE_EVIDENCE_SCOPE, LIVE_MARKET_GATE_MAXIMUM_BINARY_BYTES,
    LIVE_MARKET_GATE_MAXIMUM_DETAIL_BYTES, LIVE_MARKET_GATE_MAXIMUM_REPORT_BYTES,
    LIVE_MARKET_GATE_SCHEMA_VERSION, LiveMarketGateCompletion, LiveMarketGateEvidence,
    LiveMarketGateOutcome, LiveMarketGateRecorder,
};
#[cfg(not(target_family = "wasm"))]
pub use market_socket::{
    MAXIMUM_MARKET_SOCKET_MESSAGE_BYTES, MarketSocket, MarketSocketError, MarketSocketEvent,
    MarketSocketPoll, MarketSocketReadFailure, MarketSocketShutdown,
};
pub use network_notifications::{
    NativeNetworkMonitor, NativeNetworkMonitorCancellation, NetworkEvent, NetworkNotificationError,
};
pub use power_notifications::{
    NativePowerMonitor, NativePowerMonitorCancellation, PowerEvent, PowerNotificationError,
};
pub use user_notifications::{
    APPLICATION_IDENTIFIER, APPLICATION_NAME, NativeUserNotification, NativeUserNotificationError,
    try_send_user_notification,
};
#[cfg(target_family = "wasm")]
pub use web_diagnostics_uploader::{
    DEFAULT_DIAGNOSTICS_ENDPOINT, DiagnosticsUploaderConfig, DiagnosticsUploaderGuard,
    start_diagnostics_uploader,
};
#[cfg(target_family = "wasm")]
pub use web_http_client::{
    CancellableHttpClient, HttpAgent, HttpClientError, WebHttpError, WebHttpResponse, fetch_bytes,
};
#[cfg(target_family = "wasm")]
pub use web_market_socket::{
    MAXIMUM_MARKET_SOCKET_MESSAGE_BYTES, MarketSocket, MarketSocketError, MarketSocketEvent,
    MarketSocketPoll, MarketSocketReadFailure, MarketSocketShutdown, WebSocketFrame,
};
#[cfg(target_family = "wasm")]
pub use web_timer::sleep_ms;
