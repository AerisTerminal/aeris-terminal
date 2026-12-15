//! Bounded HTTPS client for Aeris Community & Private Scripts.
//!
//! Uses `AccountService::id_token()` internally so raw Cognito JWTs never cross
//! into the desktop UI layer. All scripts are transported strictly as raw UTF-8
//! source + metadata; compilation and execution remain strictly local.

use crate::AccountService;
use crate::account_service::SessionAuthError;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
#[cfg(not(target_family = "wasm"))]
use std::io::Read;
use std::time::Duration;

/// Why a community scripts request failed; its `Display` text is what the user is shown.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CommunityScriptsError {
    /// No service URL is configured.
    NotConfigured,
    /// The request needs a signed-in account and none is usable.
    SignedOut(SessionAuthError),
    TimedOut,
    Unreachable,
    /// Any other transport failure, with the transport's description.
    Network(String),
    /// The response body could not be read, with the reader's description.
    ResponseRead(String),
    ResponseTooLarge,
    ResponseNotUtf8,
    /// The service answered with a non-2xx status and, when present, its error message.
    Service {
        status: u16,
        message: Option<String>,
    },
    /// A 2xx response did not decode, with the decoder's description.
    Decode(String),
    /// A downloaded bundle declares a digest that is not 64 hex characters.
    InvalidDigest,
    /// A downloaded bundle's source does not hash to its declared digest.
    IntegrityMismatch,
}

impl std::fmt::Display for CommunityScriptsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotConfigured => f.write_str("Community scripts service is not configured"),
            Self::SignedOut(error) => {
                write!(f, "Sign in to your Aeris account to continue ({error})")
            }
            Self::TimedOut => f.write_str("Community scripts request timed out"),
            Self::Unreachable => f.write_str(
                "Could not reach Aeris community scripts service; check your connection",
            ),
            Self::Network(detail) => write!(f, "Community scripts network error: {detail}"),
            Self::ResponseRead(detail) => {
                write!(f, "Failed reading scripts API response: {detail}")
            }
            Self::ResponseTooLarge => f.write_str("Scripts API response exceeded size limit"),
            Self::ResponseNotUtf8 => f.write_str("Scripts API returned non-UTF-8 response"),
            Self::Service {
                status,
                message: Some(message),
            } => write!(f, "Scripts service error (HTTP {status}): {message}"),
            Self::Service {
                status,
                message: None,
            } => write!(f, "Scripts service request failed (HTTP {status})"),
            Self::Decode(detail) => write!(f, "Failed to decode scripts API response: {detail}"),
            Self::InvalidDigest => {
                f.write_str("Downloaded script bundle has an invalid SHA-256 digest")
            }
            Self::IntegrityMismatch => {
                f.write_str("Downloaded script source failed SHA-256 integrity verification")
            }
        }
    }
}

impl std::error::Error for CommunityScriptsError {}

/// Default production API endpoint for Aeris Community & Private Scripts.
pub const DEFAULT_COMMUNITY_SCRIPTS_API_URL: &str = "https://scripts-api.aeristerminal.com";

const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_RESPONSE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_UPDATE_BATCH: usize = 64;

/// Configuration for [`CommunityScriptsClient`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommunityScriptsConfig {
    pub base_url: String,
    pub timeout: Duration,
}

impl Default for CommunityScriptsConfig {
    fn default() -> Self {
        let base_url = std::env::var("AERIS_SCRIPTS_API_URL")
            .ok()
            .filter(|v| v.starts_with("https://") || v.starts_with("http://127.0.0.1"))
            .unwrap_or_else(|| DEFAULT_COMMUNITY_SCRIPTS_API_URL.to_string());
        Self {
            base_url,
            timeout: REQUEST_TIMEOUT,
        }
    }
}

/// Summary metadata for one published community or private script.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CloudScriptSummary {
    pub script_id: String,
    pub name: String,
    #[serde(default)]
    pub short_title: Option<String>,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_kind")]
    pub kind: String,
    #[serde(default = "default_visibility")]
    pub visibility: String,
    pub publisher_id: String,
    pub publisher_name: String,
    /// Whether the Scripts API marks the publisher as Aeris; absent in older responses.
    #[serde(default)]
    pub official: bool,
    pub latest_version: u32,
    #[serde(default = "default_one")]
    pub latest_sdk_epoch: u32,
    #[serde(default = "default_two")]
    pub latest_script_version: u32,
    #[serde(default)]
    pub latest_source_sha256: String,
    #[serde(default)]
    pub latest_changelog: String,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub installs: u64,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub updated_at: String,
}

/// Immutable versioned bundle downloaded from S3/CloudFront via the Scripts API.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CloudScriptBundle {
    pub schema_version: u32,
    pub script_id: String,
    pub version: u32,
    pub name: String,
    #[serde(default)]
    pub short_title: Option<String>,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_kind")]
    pub kind: String,
    #[serde(default = "default_visibility")]
    pub visibility: String,
    pub publisher_id: String,
    pub publisher_name: String,
    /// Whether the Scripts API marks the publisher as Aeris; absent in older responses.
    #[serde(default)]
    pub official: bool,
    #[serde(default = "default_one")]
    pub sdk_compatibility_epoch: u32,
    #[serde(default = "default_two")]
    pub script_version: u32,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub changelog: String,
    pub source_sha256: String,
    #[serde(default)]
    pub source_bytes: usize,
    #[serde(default)]
    pub published_at: String,
    pub source: String,
}

/// Update availability descriptor returned by `POST /v1/scripts/check-updates`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CloudScriptUpdate {
    pub script_id: String,
    pub installed_version: u32,
    pub latest_version: u32,
    pub publisher_name: String,
    /// Whether the Scripts API marks the publisher as Aeris; absent in older responses.
    #[serde(default)]
    pub official: bool,
    pub name: String,
    #[serde(default = "default_one")]
    pub latest_sdk_epoch: u32,
    #[serde(default)]
    pub latest_source_sha256: String,
    #[serde(default)]
    pub latest_changelog: String,
    #[serde(default)]
    pub updated_at: String,
}

/// Request payload to publish a brand-new script (`v1`).
#[derive(Clone, Debug, Serialize)]
pub struct PublishScriptRequest {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub short_title: Option<String>,
    pub description: String,
    pub kind: String,
    pub visibility: String,
    pub sdk_compatibility_epoch: u32,
    pub script_version: u32,
    pub capabilities: Vec<String>,
    pub tags: Vec<String>,
    pub changelog: String,
    pub source: String,
}

/// Request payload to publish a new immutable version (`vN+1`) of an owned script.
#[derive(Clone, Debug, Serialize)]
pub struct PublishVersionRequest {
    pub expected_version: u32,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub short_title: Option<String>,
    pub description: String,
    pub kind: String,
    pub visibility: String,
    pub sdk_compatibility_epoch: u32,
    pub script_version: u32,
    pub capabilities: Vec<String>,
    pub tags: Vec<String>,
    pub changelog: String,
    pub source: String,
}

/// One installed cloud script sent to the batch update checker.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct CheckUpdatesItem {
    pub script_id: String,
    pub installed_version: u32,
}

#[derive(Deserialize)]
struct ListScriptsResponse {
    items: Vec<CloudScriptSummary>,
}

#[derive(Deserialize)]
struct PublishScriptResponse {
    script: CloudScriptSummary,
}

#[derive(Deserialize)]
struct FetchVersionResponse {
    bundle: CloudScriptBundle,
}

#[derive(Deserialize)]
struct CheckUpdatesResponse {
    updates: Vec<CloudScriptUpdate>,
}

#[derive(Deserialize)]
struct ApiErrorBody {
    error: Option<String>,
}

#[derive(Serialize)]
struct CheckUpdatesBody<'a> {
    items: &'a [CheckUpdatesItem],
}

fn default_kind() -> String {
    "indicator".to_string()
}

fn default_visibility() -> String {
    "public".to_string()
}

const fn default_one() -> u32 {
    1
}

const fn default_two() -> u32 {
    2
}

/// Cloneable HTTPS client for Aeris Community & Private Scripts.
#[cfg(not(target_family = "wasm"))]
#[derive(Clone)]
pub struct CommunityScriptsClient {
    account: AccountService,
    config: CommunityScriptsConfig,
    agent: ureq::Agent,
}

#[cfg(target_family = "wasm")]
#[derive(Clone)]
pub struct CommunityScriptsClient {
    _account: AccountService,
    _config: CommunityScriptsConfig,
}

#[cfg(target_family = "wasm")]
impl CommunityScriptsClient {
    #[must_use]
    pub fn new(account: AccountService, config: CommunityScriptsConfig) -> Self {
        Self {
            _account: account,
            _config: config,
        }
    }

    pub fn list_public(
        &self,
        _query: &str,
        _kind: Option<&str>,
        _limit: usize,
    ) -> Result<Vec<CloudScriptSummary>, CommunityScriptsError> {
        Ok(Vec::new())
    }

    pub fn list_mine(&self) -> Result<Vec<CloudScriptSummary>, CommunityScriptsError> {
        Ok(Vec::new())
    }

    pub fn publish_new(
        &self,
        _request: &PublishScriptRequest,
    ) -> Result<CloudScriptSummary, CommunityScriptsError> {
        Err(CommunityScriptsError::Unreachable)
    }

    pub fn publish_version(
        &self,
        _script_id: &str,
        _request: &PublishVersionRequest,
    ) -> Result<CloudScriptSummary, CommunityScriptsError> {
        Err(CommunityScriptsError::Unreachable)
    }

    pub fn fetch_version(
        &self,
        _script_id: &str,
        _version: u32,
        _private: bool,
    ) -> Result<CloudScriptBundle, CommunityScriptsError> {
        Err(CommunityScriptsError::Unreachable)
    }

    pub fn check_updates(
        &self,
        _installed: &[CheckUpdatesItem],
    ) -> Result<Vec<CloudScriptUpdate>, CommunityScriptsError> {
        Ok(Vec::new())
    }

    pub fn delete_script(&self, _script_id: &str) -> Result<(), CommunityScriptsError> {
        Err(CommunityScriptsError::Unreachable)
    }
}

#[cfg(not(target_family = "wasm"))]
impl CommunityScriptsClient {
    #[must_use]
    pub fn new(account: AccountService, config: CommunityScriptsConfig) -> Self {
        let agent_config = ureq::Agent::config_builder()
            .timeout_global(Some(config.timeout))
            .http_status_as_error(false)
            .build();
        Self {
            account,
            config,
            agent: ureq::Agent::new_with_config(agent_config),
        }
    }

    fn endpoint(&self, path: &str) -> Result<String, CommunityScriptsError> {
        let base = self.config.base_url.trim_end_matches('/');
        if base.is_empty() {
            return Err(CommunityScriptsError::NotConfigured);
        }
        Ok(format!("{base}{path}"))
    }

    fn require_bearer(&self) -> Result<String, CommunityScriptsError> {
        self.account
            .bearer_token()
            .map(|token| format!("Bearer {}", token.as_str()))
            .map_err(CommunityScriptsError::SignedOut)
    }

    fn optional_bearer(&self) -> Option<String> {
        self.account
            .bearer_token()
            .ok()
            .map(|token| format!("Bearer {}", token.as_str()))
    }

    /// Lists public community scripts, optionally filtered by query text and kind.
    ///
    /// # Errors
    /// Returns a human-readable error if the network request fails or returns non-2xx.
    pub fn list_public(
        &self,
        query: &str,
        kind: Option<&str>,
        limit: usize,
    ) -> Result<Vec<CloudScriptSummary>, CommunityScriptsError> {
        let mut qs = vec![format!("limit={}", limit.clamp(1, 50))];
        if !query.trim().is_empty() {
            qs.push(format!("q={}", percent_encode(query.trim())));
        }
        if let Some(k) = kind.filter(|v| !v.is_empty()) {
            qs.push(format!("kind={}", percent_encode(k)));
        }
        let url = self.endpoint(&format!("/v1/scripts?{}", qs.join("&")))?;
        let response = self.agent.get(&url).call().map_err(transport_error)?;
        let parsed: ListScriptsResponse = parse_json_response(response)?;
        Ok(parsed.items)
    }

    /// Lists the signed-in user's own public and private cloud scripts.
    ///
    /// # Errors
    /// Returns an error if signed out, offline, or the API rejects the request.
    pub fn list_mine(&self) -> Result<Vec<CloudScriptSummary>, CommunityScriptsError> {
        let bearer = self.require_bearer()?;
        let url = self.endpoint("/v1/scripts/mine?limit=50")?;
        let response = self
            .agent
            .get(&url)
            .header("Authorization", &bearer)
            .call()
            .map_err(transport_error)?;
        let parsed: ListScriptsResponse = parse_json_response(response)?;
        Ok(parsed.items)
    }

    /// Publishes a brand-new script (`v1`) under the signed-in user's immutable account identity.
    ///
    /// # Errors
    /// Returns an error if signed out, validation fails, or the API rejects the publish.
    pub fn publish_new(
        &self,
        request: &PublishScriptRequest,
    ) -> Result<CloudScriptSummary, CommunityScriptsError> {
        let bearer = self.require_bearer()?;
        let url = self.endpoint("/v1/scripts")?;
        let response = self
            .agent
            .post(&url)
            .header("Authorization", &bearer)
            .send_json(request)
            .map_err(transport_error)?;
        let parsed: PublishScriptResponse = parse_json_response(response)?;
        Ok(parsed.script)
    }

    /// Publishes a new immutable version (`vN+1`) of a script owned by the signed-in user.
    ///
    /// # Errors
    /// Returns an error on version conflict, permission error, or network failure.
    pub fn publish_version(
        &self,
        script_id: &str,
        request: &PublishVersionRequest,
    ) -> Result<CloudScriptSummary, CommunityScriptsError> {
        let bearer = self.require_bearer()?;
        let url = self.endpoint(&format!(
            "/v1/scripts/{}/versions",
            percent_encode(script_id)
        ))?;
        let response = self
            .agent
            .post(&url)
            .header("Authorization", &bearer)
            .send_json(request)
            .map_err(transport_error)?;
        let parsed: PublishScriptResponse = parse_json_response(response)?;
        Ok(parsed.script)
    }

    /// Downloads one immutable script version bundle and verifies its `SHA-256` source digest.
    ///
    /// # Errors
    /// Returns an error if the download fails, the script is inaccessible, or the digest mismatches.
    pub fn fetch_version(
        &self,
        script_id: &str,
        version: u32,
        include_private_auth: bool,
    ) -> Result<CloudScriptBundle, CommunityScriptsError> {
        let encoded_id = percent_encode(script_id);
        let response = if include_private_auth {
            let bearer = self.require_bearer()?;
            let url =
                self.endpoint(&format!("/v1/scripts/mine/{encoded_id}/versions/{version}"))?;
            self.agent
                .get(&url)
                .header("Authorization", &bearer)
                .call()
                .map_err(transport_error)?
        } else {
            let url = self.endpoint(&format!("/v1/scripts/{encoded_id}/versions/{version}"))?;
            self.agent.get(&url).call().map_err(transport_error)?
        };
        let parsed: FetchVersionResponse = parse_json_response(response)?;
        verify_bundle_integrity(&parsed.bundle)?;
        Ok(parsed.bundle)
    }

    /// Checks a batch of installed cloud scripts for newer publisher versions.
    ///
    /// Uses the authenticated route when a Cognito session is active so private scripts are
    /// checked alongside public community scripts; falls back to the public route otherwise.
    ///
    /// # Errors
    /// Returns an error if the request fails or returns non-2xx.
    pub fn check_updates(
        &self,
        items: &[CheckUpdatesItem],
    ) -> Result<Vec<CloudScriptUpdate>, CommunityScriptsError> {
        if items.is_empty() {
            return Ok(Vec::new());
        }
        let capped = &items[..items.len().min(MAX_UPDATE_BATCH)];
        let body = CheckUpdatesBody { items: capped };
        let response = if let Some(bearer) = self.optional_bearer() {
            let url = self.endpoint("/v1/scripts/mine/check-updates")?;
            self.agent
                .post(&url)
                .header("Authorization", &bearer)
                .send_json(&body)
                .map_err(transport_error)?
        } else {
            let url = self.endpoint("/v1/scripts/check-updates")?;
            self.agent
                .post(&url)
                .send_json(&body)
                .map_err(transport_error)?
        };
        let parsed: CheckUpdatesResponse = parse_json_response(response)?;
        Ok(parsed.updates)
    }

    /// Permanently deletes a script owned by the signed-in user from Aeris Cloud
    /// (delists it from the catalog and removes all stored versions and bundles).
    ///
    /// # Errors
    /// Returns an error if signed out, unauthorized, not found, or the network fails.
    pub fn delete_script(&self, script_id: &str) -> Result<(), CommunityScriptsError> {
        let bearer = self.require_bearer()?;
        let url = self.endpoint(&format!("/v1/scripts/{}", percent_encode(script_id)))?;
        let response = self
            .agent
            .delete(&url)
            .header("Authorization", &bearer)
            .call()
            .map_err(transport_error)?;
        let _parsed: serde_json::Value = parse_json_response(response)?;
        Ok(())
    }
}

/// Verifies that the downloaded bundle's raw `.rs` source matches its declared `SHA-256` digest.
///
/// # Errors
/// Returns an error if the digest is malformed or does not match the source bytes.
pub fn verify_bundle_integrity(bundle: &CloudScriptBundle) -> Result<(), CommunityScriptsError> {
    if bundle.source_sha256.len() != 64 {
        return Err(CommunityScriptsError::InvalidDigest);
    }
    let mut hasher = Sha256::new();
    hasher.update(bundle.source.as_bytes());
    let actual = hex_lower(&hasher.finalize());
    if !actual.eq_ignore_ascii_case(&bundle.source_sha256) {
        return Err(CommunityScriptsError::IntegrityMismatch);
    }
    Ok(())
}

const LOWER_HEX: &[u8; 16] = b"0123456789abcdef";
const UPPER_HEX: &[u8; 16] = b"0123456789ABCDEF";

fn push_hex_byte(out: &mut String, byte: u8, digits: &[u8; 16]) {
    out.push(char::from(digits[usize::from(byte >> 4)]));
    out.push(char::from(digits[usize::from(byte & 0x0f)]));
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        push_hex_byte(&mut out, byte, LOWER_HEX);
    }
    out
}

fn percent_encode(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push('%');
            push_hex_byte(&mut out, byte, UPPER_HEX);
        }
    }
    out
}

#[cfg(not(target_family = "wasm"))]
fn read_bounded_body(
    mut response: ureq::http::Response<ureq::Body>,
) -> Result<(u16, String), CommunityScriptsError> {
    let status = response.status().as_u16();
    let mut buf = Vec::new();
    response
        .body_mut()
        .as_reader()
        .take(MAX_RESPONSE_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|err| CommunityScriptsError::ResponseRead(err.to_string()))?;
    if buf.len() as u64 > MAX_RESPONSE_BYTES {
        return Err(CommunityScriptsError::ResponseTooLarge);
    }
    let text = String::from_utf8(buf).map_err(|_| CommunityScriptsError::ResponseNotUtf8)?;
    Ok((status, text))
}

#[cfg(not(target_family = "wasm"))]
fn parse_json_response<T: for<'de> Deserialize<'de>>(
    response: ureq::http::Response<ureq::Body>,
) -> Result<T, CommunityScriptsError> {
    let (status, text) = read_bounded_body(response)?;
    if !(200..300).contains(&status) {
        let message = serde_json::from_str::<ApiErrorBody>(&text)
            .ok()
            .and_then(|body| body.error)
            .filter(|msg| !msg.trim().is_empty());
        return Err(CommunityScriptsError::Service { status, message });
    }
    serde_json::from_str(&text).map_err(|err| CommunityScriptsError::Decode(err.to_string()))
}

#[cfg(not(target_family = "wasm"))]
fn transport_error(error: ureq::Error) -> CommunityScriptsError {
    match error {
        ureq::Error::Timeout(_) => CommunityScriptsError::TimedOut,
        ureq::Error::HostNotFound | ureq::Error::ConnectionFailed => {
            CommunityScriptsError::Unreachable
        }
        other => CommunityScriptsError::Network(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundle_integrity_accepts_matching_sha256_and_rejects_tampering() {
        let source = "//@version=2\npub fn run(_ctx: &mut super::Ctx<'_>) {}".to_string();
        let mut hasher = Sha256::new();
        hasher.update(source.as_bytes());
        let digest = hex_lower(&hasher.finalize());

        let mut bundle = CloudScriptBundle {
            schema_version: 1,
            script_id: "sc_abc123".to_string(),
            version: 1,
            name: "Test".to_string(),
            short_title: None,
            description: String::new(),
            kind: "indicator".to_string(),
            visibility: "public".to_string(),
            publisher_id: "sub-1".to_string(),
            publisher_name: "Alice".to_string(),
            official: false,
            sdk_compatibility_epoch: 1,
            script_version: 2,
            capabilities: vec!["MarketBars".to_string()],
            tags: Vec::new(),
            changelog: "Initial".to_string(),
            source_sha256: digest,
            source_bytes: source.len(),
            published_at: "2026-12-03T00:00:00Z".to_string(),
            source,
        };
        assert!(verify_bundle_integrity(&bundle).is_ok());

        bundle.source.push_str("\n// tampered");
        assert!(verify_bundle_integrity(&bundle).is_err());
    }

    #[test]
    fn percent_encode_preserves_unreserved_and_escapes_spaces() {
        assert_eq!(percent_encode("vwap band+1"), "vwap%20band%2B1");
        assert_eq!(percent_encode("sc_abc-1.0"), "sc_abc-1.0");
    }
}
