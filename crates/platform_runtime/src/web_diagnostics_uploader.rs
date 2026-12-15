//! No-op diagnostics uploader boundary for browser (`wasm32`) targets.

use std::path::PathBuf;

/// Default HTTPS ingestion endpoint.
pub const DEFAULT_DIAGNOSTICS_ENDPOINT: &str = "https://diagnostics.aeristerminal.com/v1/reports";

/// Configuration for the background diagnostics uploader (unused on browser builds).
#[derive(Clone, Debug)]
pub struct DiagnosticsUploaderConfig {
    pub logs_directory: PathBuf,
    pub log_path: PathBuf,
    pub app_version: String,
    pub release_identity: String,
    pub install_generation: u64,
    pub endpoint: String,
    pub enabled: bool,
}

impl DiagnosticsUploaderConfig {
    /// Builds disabled uploader config for browser targets.
    #[must_use]
    pub fn for_desktop(
        logs_directory: PathBuf,
        log_path: PathBuf,
        app_version: impl Into<String>,
        release_identity: impl Into<String>,
        install_generation: u64,
        _readiness_mode: bool,
    ) -> Self {
        Self {
            logs_directory,
            log_path,
            app_version: app_version.into(),
            release_identity: release_identity.into(),
            install_generation,
            endpoint: DEFAULT_DIAGNOSTICS_ENDPOINT.to_string(),
            enabled: false,
        }
    }
}

/// No-op uploader guard on browser targets.
pub struct DiagnosticsUploaderGuard;

/// Returns a no-op guard on browser targets without spawning background threads.
#[must_use]
pub fn start_diagnostics_uploader(_config: DiagnosticsUploaderConfig) -> DiagnosticsUploaderGuard {
    DiagnosticsUploaderGuard
}
