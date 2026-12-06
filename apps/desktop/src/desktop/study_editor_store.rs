//! Durable on-disk store and static pre-compile validator for Phase L user-authored
//! Rust study projects.
//!
//! Each project lives in `<root>/study_projects/<identifier>/` with:
//! - `manifest.json` (versioned [`StudyProjectManifest`])
//! - `lib.rs` (current editable Rust source)
//! - `last_good.rs` (optional last-known-good source preserved across failed edits)
//!
//! This module owns source persistence and static sandbox-policy diagnostics only;
//! it never calculates studies, opens provider sessions, or loads native libraries.

use aeris_contracts::WorkspaceChartStudyState;
use aeris_study_sdk::builders::{StudyDefinitionBuilder, StudyOutputBuilder, StudySettingBuilder};
use aeris_study_sdk::project::{
    CURRENT_AERIS_SCRIPT_VERSION, CloudStudyOrigin, CloudStudyVisibility,
    MAXIMUM_STUDY_DIAGNOSTICS, MAXIMUM_STUDY_SOURCE_BYTES, MAXIMUM_USER_STUDY_PROJECTS,
    StudyDiagnostic, StudyDiagnosticSeverity, StudyProject, StudyProjectCapability,
    StudyProjectLibrary, StudyProjectManifest, StudyScriptKind, validate_study_source,
};
use aeris_study_sdk::sandbox::{STUDY_SANDBOX_ABI_VERSION, StudySandboxLimits};
use aeris_study_sdk::strategy::StrategyConfig;
use aeris_study_sdk::toolchain::{
    PreviewFixturePreset, STUDY_SANDBOX_TARGET_TRIPLE, STUDY_TOOLCHAIN_POLICY_VERSION,
    StudyArtifactCacheKey, StudyDevPackStatus, StudyPreviewFixture,
};
use aeris_study_sdk::wasm_runtime::{
    CompiledWasmStudy, MAX_WASM_SECONDARY_SERIES, WasmSecondaryRequestSpec, WasmStudyRuntimeSpec,
    WasmStudyTelemetry, WasmStudyTelemetrySink,
};
use aeris_study_sdk::{
    BarSeriesKey, MarketStream, NativeStudyRegistration, STUDY_UPDATE_MODE_SETTING_ID,
    StreamRequirements, StudyColor, StudyDecimal, StudyFillSpec, StudyInvalidationPolicy,
    StudyLevelSpec, StudyLineStyle, StudyMtfConfirmation, StudyMtfGapPolicy,
    StudyOutputPresentation, StudyPaneTarget, StudyPlotKind, StudyPointStyle, StudySession,
    StudySettingChoiceOption, StudySettingSpec, StudySettingValue, StudySettings, StudySource,
    StudyTimeframe, StudyUpdateCadence,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

const PROJECTS_DIR_NAME: &str = "study_projects";
const HISTORY_DIR_NAME: &str = "history";
const MAXIMUM_HISTORY_SNAPSHOTS: usize = 16;
const MAXIMUM_LIBRARY_IMPORTS: usize = 4;
const ARTIFACT_CACHE_DIR_NAME: &str = ".artifact_cache";
const MAXIMUM_RETAINED_ARTIFACT_CACHE_ENTRIES: usize = 128;
const MANIFEST_FILE_NAME: &str = "manifest.json";
const SOURCE_FILE_NAME: &str = "lib.rs";
const LAST_GOOD_FILE_NAME: &str = "last_good.rs";
const LAST_GOOD_WASM_FILE_NAME: &str = "last_good.wasm";

const RUSTC_MINIMUM_VERSION: (u32, u32) = (1, 85);
const RUSTC_BUILD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(45);

static BUILD_DIR_NONCE: AtomicU64 = AtomicU64::new(1);
static DEV_PACK_CACHE: Mutex<Option<StudyDevPackStatus>> = Mutex::new(None);
/// Tracks the currently executing `rustc` child PID and cancellation flag so clicking Build
/// repeatedly kills any superseded compiler process instead of running unbounded concurrent builds.
static ACTIVE_BUILD_SLOT: Mutex<Option<ActiveRustcProcess>> = Mutex::new(None);

struct ActiveRustcProcess {
    build_id: u64,
    cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
    child_pid: Option<u32>,
}

fn kill_pid_if_running(pid: u32) {
    #[cfg(windows)]
    {
        let _ = hidden_command("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .output()
            .ok();
    }
    #[cfg(not(windows))]
    {
        let _ = hidden_command("kill")
            .args(["-9", &pid.to_string()])
            .output()
            .ok();
    }
}

/// Cancels any active study compilation and kills its child `rustc` process if still running.
pub(crate) fn cancel_active_study_build() {
    let pid_to_kill = ACTIVE_BUILD_SLOT.lock().ok().and_then(|guard| {
        if let Some(active) = guard.as_ref() {
            active.cancelled.store(true, Ordering::Release);
            active.child_pid
        } else {
            None
        }
    });
    if let Some(pid) = pid_to_kill {
        kill_pid_if_running(pid);
    }
}

/// Creates a `Command` that never flashes a console window on Windows GUI builds.
fn hidden_command(program: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    let mut cmd = std::process::Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Resolves a Rust toolchain binary (`rustc` or `rustup`) from `$CARGO_HOME/bin` or
/// `~/.cargo/bin` first so an in-app Dev Pack install works immediately without restarting Aeris,
/// falling back to standard `PATH` resolution.
fn resolve_toolchain_binary(name: &str) -> PathBuf {
    #[cfg(windows)]
    let file_name = format!("{name}.exe");
    #[cfg(not(windows))]
    let file_name = name.to_string();

    if let Ok(cargo_home) = std::env::var("CARGO_HOME") {
        let candidate = PathBuf::from(cargo_home).join("bin").join(&file_name);
        if candidate.is_file() {
            return candidate;
        }
    }
    #[cfg(windows)]
    let home = std::env::var("USERPROFILE").ok();
    #[cfg(not(windows))]
    let home = std::env::var("HOME").ok();

    if let Some(home_dir) = home {
        let candidate = PathBuf::from(home_dir)
            .join(".cargo")
            .join("bin")
            .join(&file_name);
        if candidate.is_file() {
            return candidate;
        }
    }
    PathBuf::from(name)
}

#[derive(Debug, Deserialize, Serialize)]
struct StoredCloudStudyOrigin {
    cloud_id: String,
    publisher_id: String,
    publisher_name: String,
    /// Omitted when false so manifests of non-official scripts keep their bytes.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    official: bool,
    visibility: String,
    installed_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    latest_known_version: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    latest_changelog: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    description: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
struct StoredManifest {
    manifest_version: u32,
    identifier: String,
    name: String,
    #[serde(default)]
    short_title: Option<String>,
    #[serde(default = "default_legacy_script_version")]
    script_version: u32,
    #[serde(default = "default_manifest_kind")]
    kind: String,
    #[serde(default)]
    favorite: bool,
    sdk_compatibility_epoch: u32,
    implementation_revision: u32,
    capabilities: Vec<String>,
    last_good_source_sha256: Option<String>,
    last_good_artifact_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cloud: Option<StoredCloudStudyOrigin>,
}

fn default_legacy_script_version() -> u32 {
    1
}

fn default_manifest_kind() -> String {
    "indicator".to_string()
}

fn script_kind_to_str(kind: StudyScriptKind) -> &'static str {
    match kind {
        StudyScriptKind::Indicator => "indicator",
        StudyScriptKind::Strategy => "strategy",
        StudyScriptKind::Library => "library",
    }
}

fn script_kind_from_str(value: &str) -> StudyScriptKind {
    match value {
        "strategy" => StudyScriptKind::Strategy,
        "library" => StudyScriptKind::Library,
        _ => StudyScriptKind::Indicator,
    }
}

fn capability_to_str(cap: StudyProjectCapability) -> &'static str {
    match cap {
        StudyProjectCapability::MarketBars => "market_bars",
        StudyProjectCapability::MarketMicrostructure => "market_microstructure",
        StudyProjectCapability::MultiContextRequests => "multi_context_requests",
        StudyProjectCapability::SemanticScene => "semantic_scene",
        StudyProjectCapability::ChartViewportContext => "chart_viewport_context",
        StudyProjectCapability::StudyAlerts => "study_alerts",
    }
}

fn capability_from_str(value: &str) -> Option<StudyProjectCapability> {
    match value {
        "market_bars" | "MarketBars" => Some(StudyProjectCapability::MarketBars),
        "market_microstructure" | "MarketMicrostructure" => {
            Some(StudyProjectCapability::MarketMicrostructure)
        }
        "multi_context_requests" | "MultiContextRequests" => {
            Some(StudyProjectCapability::MultiContextRequests)
        }
        "semantic_scene" | "SemanticScene" => Some(StudyProjectCapability::SemanticScene),
        "chart_viewport_context" | "ChartViewportContext" => {
            Some(StudyProjectCapability::ChartViewportContext)
        }
        "study_alerts" | "StudyAlerts" => Some(StudyProjectCapability::StudyAlerts),
        _ => None,
    }
}

pub(crate) fn capabilities_as_wire_strings(
    capabilities: &BTreeSet<StudyProjectCapability>,
) -> Vec<String> {
    if capabilities.is_empty() {
        return vec!["market_bars".to_string()];
    }
    capabilities
        .iter()
        .map(|&cap| capability_to_str(cap).to_string())
        .collect()
}

/// Canonical local project identifier for an installed community/cloud script.
#[must_use]
pub(crate) fn community_study_identifier(cloud_id: &str) -> String {
    format!("community.{cloud_id}")
}

impl From<&StudyProjectManifest> for StoredManifest {
    fn from(manifest: &StudyProjectManifest) -> Self {
        Self {
            manifest_version: manifest.manifest_version,
            identifier: manifest.identifier.clone(),
            name: manifest.name.clone(),
            short_title: manifest.short_title.clone(),
            script_version: manifest.script_version,
            kind: script_kind_to_str(manifest.kind).to_string(),
            favorite: manifest.favorite,
            sdk_compatibility_epoch: manifest.sdk_compatibility_epoch,
            implementation_revision: manifest.implementation_revision,
            capabilities: manifest
                .capabilities
                .iter()
                .map(|&cap| capability_to_str(cap).to_string())
                .collect(),
            last_good_source_sha256: manifest.last_good_source_sha256.clone(),
            last_good_artifact_sha256: manifest.last_good_artifact_sha256.clone(),
            cloud: manifest.cloud.as_ref().map(|cloud| StoredCloudStudyOrigin {
                cloud_id: cloud.cloud_id.clone(),
                publisher_id: cloud.publisher_id.clone(),
                publisher_name: cloud.publisher_name.clone(),
                official: cloud.official,
                visibility: cloud.visibility.as_str().to_string(),
                installed_version: cloud.installed_version,
                latest_known_version: cloud.latest_known_version,
                latest_changelog: cloud.latest_changelog.clone(),
                description: cloud.description.clone(),
            }),
        }
    }
}

impl TryFrom<StoredManifest> for StudyProjectManifest {
    type Error = String;

    fn try_from(stored: StoredManifest) -> Result<Self, Self::Error> {
        let mut capabilities = BTreeSet::new();
        for raw in stored.capabilities {
            let cap = capability_from_str(&raw)
                .ok_or_else(|| format!("unknown study capability `{raw}`"))?;
            capabilities.insert(cap);
        }
        let cloud = stored.cloud.map(|c| CloudStudyOrigin {
            cloud_id: c.cloud_id,
            publisher_id: c.publisher_id,
            publisher_name: c.publisher_name,
            official: c.official,
            visibility: CloudStudyVisibility::from_str_id(&c.visibility)
                .unwrap_or(CloudStudyVisibility::Private),
            installed_version: c.installed_version.max(1),
            latest_known_version: c.latest_known_version,
            latest_changelog: c.latest_changelog,
            description: c.description,
        });
        let manifest = Self {
            manifest_version: stored.manifest_version,
            identifier: stored.identifier,
            name: stored.name,
            short_title: stored.short_title,
            script_version: stored.script_version,
            kind: script_kind_from_str(&stored.kind),
            favorite: stored.favorite,
            sdk_compatibility_epoch: stored.sdk_compatibility_epoch,
            implementation_revision: stored.implementation_revision,
            capabilities,
            last_good_source_sha256: stored.last_good_source_sha256,
            last_good_artifact_sha256: stored.last_good_artifact_sha256,
            cloud,
        };
        manifest
            .validate()
            .map_err(|error| format!("invalid study manifest: {error:?}"))?;
        Ok(manifest)
    }
}

/// One parsed `@output:` declaration from a user study's header comments.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ParsedStudyOutputSpec {
    pub(crate) identifier: String,
    pub(crate) title: String,
    pub(crate) plot: StudyPlotKind,
    /// Optional CSS `#RRGGBB` or `#RRGGBBAA` color override.
    pub(crate) color: Option<String>,
    pub(crate) line_width: Option<u32>,
    pub(crate) presentation: StudyOutputPresentation,
}

/// One parsed secondary market request (`@request_tf:` or `@request_symbol:`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ParsedSecondaryRequest {
    pub(crate) alias: String,
    /// Optional explicit symbol (`"instrument_id"` or `"provider_id/instrument_id"`). `None` = primary chart symbol.
    pub(crate) symbol: Option<String>,
    pub(crate) timeframe: StudyTimeframe,
    pub(crate) confirmation: StudyMtfConfirmation,
    pub(crate) gaps: StudyMtfGapPolicy,
}

/// Complete declarative presentation metadata parsed from a user study's header comments
/// and Pine-style `indicator!(...)` / `strategy!(...)` / `library!(...)` header macros.
/// Bitset of optional market-stream and rendering capabilities declared or used by a study.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct StudyCapabilities(u8);

impl StudyCapabilities {
    pub(crate) const ORDER_FLOW: u8 = 1 << 0;
    pub(crate) const FOOTPRINT: u8 = 1 << 1;
    pub(crate) const QUOTES_DEPTH: u8 = 1 << 2;
    pub(crate) const OPEN_INTEREST: u8 = 1 << 3;
    pub(crate) const LIQUIDATIONS: u8 = 1 << 4;
    pub(crate) const VIEWPORT: u8 = 1 << 5;
    pub(crate) const PER_POINT_COLORS: u8 = 1 << 6;

    #[must_use]
    pub(crate) const fn has(self, flag: u8) -> bool {
        self.0 & flag != 0
    }

    pub(crate) fn set(&mut self, flag: u8) {
        self.0 |= flag;
    }

    pub(crate) fn set_if(&mut self, flag: u8, enabled: bool) {
        if enabled {
            self.set(flag);
        }
    }

    #[must_use]
    pub(crate) const fn requires_trades(self) -> bool {
        self.has(Self::ORDER_FLOW | Self::FOOTPRINT | Self::LIQUIDATIONS)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ParsedStudySpec {
    pub(crate) script_version: u32,
    pub(crate) kind: StudyScriptKind,
    pub(crate) declared_title: Option<String>,
    pub(crate) short_title: Option<String>,
    pub(crate) pane: StudyPaneTarget,
    pub(crate) line_width: u32,
    pub(crate) value_format: aeris_chart_integration::ChartStudyValueFormat,
    pub(crate) default_timeframe: Option<StudyTimeframe>,
    pub(crate) update_cadence: StudyUpdateCadence,
    pub(crate) strategy_config: StrategyConfig,
    pub(crate) inputs: Vec<StudySettingSpec>,
    pub(crate) outputs: Vec<ParsedStudyOutputSpec>,
    pub(crate) fills: Vec<(StudyFillSpec, Option<StudyColor>)>,
    pub(crate) levels: Vec<StudyLevelSpec>,
    pub(crate) secondary_requests: Vec<ParsedSecondaryRequest>,
    pub(crate) ltf_requests: Vec<ParsedSecondaryRequest>,
    pub(crate) sessions: Vec<StudySession>,
    pub(crate) timezone_override: Option<String>,
    pub(crate) capabilities: StudyCapabilities,
}

/// Parses `//@version=N` from the top of `source` (defaults to `1` if omitted).
#[must_use]
pub(crate) fn parse_script_version(source: &str) -> u32 {
    for raw_line in source.lines().take(16) {
        let trimmed = raw_line.trim();
        let Some(comment) = trimmed.strip_prefix("//") else {
            continue;
        };
        let rest = comment.trim();
        if let Some(after_at) = rest.strip_prefix('@')
            && let Some(ver_raw) = after_at
                .trim_start()
                .strip_prefix("version")
                .and_then(|s| s.trim_start().strip_prefix('='))
            && let Ok(ver) = ver_raw.trim().parse::<u32>()
        {
            return ver;
        }
    }
    1
}

fn parse_decimal_literal(raw: &str) -> Option<StudyDecimal> {
    let trimmed = raw.trim();
    if let Some((whole, frac)) = trimmed.split_once('.') {
        let scale = u8::try_from(frac.len()).ok()?;
        let digits = format!("{whole}{frac}");
        let mantissa = digits.parse::<i64>().ok()?;
        Some(StudyDecimal { mantissa, scale })
    } else {
        let mantissa = trimmed.parse::<i64>().ok()?;
        Some(StudyDecimal { mantissa, scale: 0 })
    }
}

fn parse_line_style(raw: &str) -> StudyLineStyle {
    match raw.trim().to_ascii_lowercase().as_str() {
        "dashed" | "dash" => StudyLineStyle::Dashed,
        "dotted" | "dot" => StudyLineStyle::Dotted,
        _ => StudyLineStyle::Solid,
    }
}

fn parse_plot_kind(raw: &str) -> StudyPlotKind {
    match raw.trim().to_ascii_lowercase().as_str() {
        "histogram" | "hist" => StudyPlotKind::Histogram,
        "area" => StudyPlotKind::Area,
        "columns" | "bars" => StudyPlotKind::Columns,
        "stepline" | "step" => StudyPlotKind::StepLine,
        "circles" | "dots" => StudyPlotKind::Circles,
        "cross" => StudyPlotKind::Cross,
        _ => StudyPlotKind::Line,
    }
}

fn parse_study_source_literal(raw: &str) -> Option<StudySource> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "open" => Some(StudySource::Open),
        "high" => Some(StudySource::High),
        "low" => Some(StudySource::Low),
        "close" => Some(StudySource::Close),
        "hl2" => Some(StudySource::Hl2),
        "hlc3" => Some(StudySource::Hlc3),
        "ohlc4" => Some(StudySource::Ohlc4),
        "volume" | "vol" => Some(StudySource::Volume),
        _ => None,
    }
}

fn parse_hex_study_color(raw: &str) -> Option<StudyColor> {
    let hex = raw.trim().strip_prefix('#')?;
    if !hex.is_ascii() {
        return None;
    }
    match hex.len() {
        6 => {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            Some(StudyColor { r, g, b, a: 255 })
        }
        8 => {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            let a = u8::from_str_radix(&hex[6..8], 16).ok()?;
            Some(StudyColor { r, g, b, a })
        }
        _ => None,
    }
}

fn split_top_level_args(body: &str) -> Vec<&str> {
    let bytes = body.as_bytes();
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut idx = 0usize;
    let mut paren_depth = 0usize;
    let mut bracket_depth = 0usize;
    let mut brace_depth = 0usize;

    while idx < bytes.len() {
        // Line comment `// ...`
        if idx + 1 < bytes.len() && bytes[idx] == b'/' && bytes[idx + 1] == b'/' {
            idx += 2;
            while idx < bytes.len() && bytes[idx] != b'\n' {
                idx += 1;
            }
            continue;
        }
        // Block comment `/* ... */`
        if idx + 1 < bytes.len() && bytes[idx] == b'/' && bytes[idx + 1] == b'*' {
            idx += 2;
            while idx + 1 < bytes.len() && !(bytes[idx] == b'*' && bytes[idx + 1] == b'/') {
                idx += 1;
            }
            idx = (idx + 2).min(bytes.len());
            continue;
        }
        // Raw string literal `r"..."` or `r#"..."#`
        if bytes[idx] == b'r'
            && let Some(end_idx) = scan_raw_string_end(bytes, idx)
        {
            idx = end_idx;
            continue;
        }
        // Normal string literal `"..."`
        if bytes[idx] == b'"' {
            idx += 1;
            while idx < bytes.len() {
                if bytes[idx] == b'\\' {
                    idx = (idx + 2).min(bytes.len());
                } else if bytes[idx] == b'"' {
                    idx += 1;
                    break;
                } else {
                    idx += 1;
                }
            }
            continue;
        }
        // Char literal `'c'` or `'\''` (avoid mistaking lifetimes like `'a` for char literals)
        if bytes[idx] == b'\''
            && let Some(end_idx) = scan_char_literal_end(bytes, idx)
        {
            idx = end_idx;
            continue;
        }
        match bytes[idx] {
            b'(' => paren_depth += 1,
            b')' => paren_depth = paren_depth.saturating_sub(1),
            b'[' => bracket_depth += 1,
            b']' => bracket_depth = bracket_depth.saturating_sub(1),
            b'{' => brace_depth += 1,
            b'}' => brace_depth = brace_depth.saturating_sub(1),
            b',' if paren_depth == 0 && bracket_depth == 0 && brace_depth == 0 => {
                let slice = body[start..idx].trim();
                if !slice.is_empty() {
                    parts.push(slice);
                }
                start = idx + 1;
            }
            _ => {}
        }
        idx += 1;
    }
    let tail = body[start..].trim();
    if !tail.is_empty() {
        parts.push(tail);
    }
    parts
}

fn scan_raw_string_end(bytes: &[u8], r_idx: usize) -> Option<usize> {
    let mut pos = r_idx + 1;
    let mut hashes = 0usize;
    while pos < bytes.len() && bytes[pos] == b'#' {
        hashes += 1;
        pos += 1;
    }
    if pos >= bytes.len() || bytes[pos] != b'"' {
        return None;
    }
    pos += 1;
    while pos < bytes.len() {
        if bytes[pos] == b'"' {
            let mut match_hashes = 0usize;
            while match_hashes < hashes
                && pos + 1 + match_hashes < bytes.len()
                && bytes[pos + 1 + match_hashes] == b'#'
            {
                match_hashes += 1;
            }
            if match_hashes == hashes {
                return Some(pos + 1 + hashes);
            }
        }
        pos += 1;
    }
    Some(bytes.len())
}

fn scan_char_literal_end(bytes: &[u8], quote_idx: usize) -> Option<usize> {
    let mut pos = quote_idx + 1;
    if pos >= bytes.len() {
        return None;
    }
    if bytes[pos] == b'\\' {
        pos += 1;
        while pos < bytes.len() && pos < quote_idx + 8 {
            if bytes[pos] == b'\'' {
                return Some(pos + 1);
            }
            pos += 1;
        }
        return None;
    }
    let ch_len = std::str::from_utf8(&bytes[pos..])
        .ok()
        .and_then(|s| s.chars().next().map(char::len_utf8))?;
    let close_idx = pos + ch_len;
    (close_idx < bytes.len() && bytes[close_idx] == b'\'').then_some(close_idx + 1)
}

fn unquote_string_literal(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if let Some(inner) = trimmed.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some('t') => out.push('\t'),
                    Some('\\') | None => out.push('\\'),
                    Some('"') => out.push('"'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                }
            } else {
                out.push(ch);
            }
        }
        return Some(out);
    }
    if let Some(after_r) = trimmed.strip_prefix('r') {
        let hashes = after_r.bytes().take_while(|&b| b == b'#').count();
        let rest = &after_r[hashes..];
        let suffix = "#".repeat(hashes);
        if let Some(inner) = rest
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix(&format!("\"{suffix}")))
        {
            return Some(inner.to_string());
        }
    }
    None
}

fn is_valid_macro_key(key: &str) -> bool {
    !key.is_empty()
        && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && !key.as_bytes()[0].is_ascii_digit()
}

fn byte_offset_to_line_col(source: &str, offset: usize) -> (u32, u32) {
    let clamped = offset.min(source.len());
    let prefix = &source[..clamped];
    let line =
        u32::try_from(prefix.bytes().filter(|&b| b == b'\n').count() + 1).unwrap_or(u32::MAX);
    let col_bytes = prefix.rsplit('\n').next().map_or(0, str::len);
    let col = u32::try_from(col_bytes + 1).unwrap_or(u32::MAX);
    (line, col)
}

struct ParsedHeaderMacro {
    kind: StudyScriptKind,
    declared_title: Option<String>,
    short_title: Option<String>,
    pane: Option<StudyPaneTarget>,
    value_format: Option<aeris_chart_integration::ChartStudyValueFormat>,
    default_timeframe: Option<StudyTimeframe>,
    update_cadence: Option<StudyUpdateCadence>,
    strategy_config: StrategyConfig,
    diagnostics: Vec<StudyDiagnostic>,
}

#[allow(clippy::too_many_lines)]
fn parse_header_macro_call(source: &str) -> Option<ParsedHeaderMacro> {
    // Limit scan to the first 120 lines while preserving exact byte offsets into `source`
    // for accurate line:column diagnostics and without stripping `//` inside string literals.
    let scan_end = source
        .match_indices('\n')
        .nth(119)
        .map_or(source.len(), |(idx, _)| idx + 1);
    let window = &source[..scan_end];
    let bytes = window.as_bytes();

    let mut idx = 0usize;
    let mut found: Option<(usize, StudyScriptKind, usize)> = None;
    while idx < bytes.len() {
        if idx + 1 < bytes.len() && bytes[idx] == b'/' && bytes[idx + 1] == b'/' {
            idx += 2;
            while idx < bytes.len() && bytes[idx] != b'\n' {
                idx += 1;
            }
            continue;
        }
        if idx + 1 < bytes.len() && bytes[idx] == b'/' && bytes[idx + 1] == b'*' {
            idx += 2;
            while idx + 1 < bytes.len() && !(bytes[idx] == b'*' && bytes[idx + 1] == b'/') {
                idx += 1;
            }
            idx = (idx + 2).min(bytes.len());
            continue;
        }
        if bytes[idx] == b'r'
            && let Some(end_idx) = scan_raw_string_end(bytes, idx)
        {
            idx = end_idx;
            continue;
        }
        if bytes[idx] == b'"' {
            idx += 1;
            while idx < bytes.len() {
                if bytes[idx] == b'\\' {
                    idx = (idx + 2).min(bytes.len());
                } else if bytes[idx] == b'"' {
                    idx += 1;
                    break;
                } else {
                    idx += 1;
                }
            }
            continue;
        }
        if bytes[idx] == b'\''
            && let Some(end_idx) = scan_char_literal_end(bytes, idx)
        {
            idx = end_idx;
            continue;
        }
        let rest = &window[idx..];
        let prev_is_ident =
            idx > 0 && (bytes[idx - 1].is_ascii_alphanumeric() || bytes[idx - 1] == b'_');
        if !prev_is_ident {
            for (needle, kind) in [
                ("indicator!(", StudyScriptKind::Indicator),
                ("strategy!(", StudyScriptKind::Strategy),
                ("library!(", StudyScriptKind::Library),
            ] {
                if rest.starts_with(needle) {
                    found = Some((idx, kind, needle.len()));
                    break;
                }
            }
            if found.is_some() {
                break;
            }
        }
        idx += 1;
    }

    let (start_pos, kind, needle_len) = found?;
    let body_start = start_pos + needle_len;
    let after_open = &window[body_start..];
    let after_bytes = after_open.as_bytes();
    let mut depth = 1usize;
    let mut end_rel = None;
    let mut cur = 0usize;
    while cur < after_bytes.len() {
        if cur + 1 < after_bytes.len() && after_bytes[cur] == b'/' && after_bytes[cur + 1] == b'/' {
            cur += 2;
            while cur < after_bytes.len() && after_bytes[cur] != b'\n' {
                cur += 1;
            }
            continue;
        }
        if cur + 1 < after_bytes.len() && after_bytes[cur] == b'/' && after_bytes[cur + 1] == b'*' {
            cur += 2;
            while cur + 1 < after_bytes.len()
                && !(after_bytes[cur] == b'*' && after_bytes[cur + 1] == b'/')
            {
                cur += 1;
            }
            cur = (cur + 2).min(after_bytes.len());
            continue;
        }
        if after_bytes[cur] == b'r'
            && let Some(end_idx) = scan_raw_string_end(after_bytes, cur)
        {
            cur = end_idx;
            continue;
        }
        if after_bytes[cur] == b'"' {
            cur += 1;
            while cur < after_bytes.len() {
                if after_bytes[cur] == b'\\' {
                    cur = (cur + 2).min(after_bytes.len());
                } else if after_bytes[cur] == b'"' {
                    cur += 1;
                    break;
                } else {
                    cur += 1;
                }
            }
            continue;
        }
        if after_bytes[cur] == b'\''
            && let Some(end_idx) = scan_char_literal_end(after_bytes, cur)
        {
            cur = end_idx;
            continue;
        }
        match after_bytes[cur] {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    end_rel = Some(cur);
                    break;
                }
            }
            _ => {}
        }
        cur += 1;
    }

    let mut out = ParsedHeaderMacro {
        kind,
        declared_title: None,
        short_title: None,
        pane: None,
        value_format: None,
        default_timeframe: None,
        update_cadence: None,
        strategy_config: StrategyConfig::default(),
        diagnostics: Vec::new(),
    };
    let Some(end_pos) = end_rel else {
        let (line, column) = byte_offset_to_line_col(source, start_pos);
        out.diagnostics.push(StudyDiagnostic {
            severity: StudyDiagnosticSeverity::Error,
            line,
            column,
            code: Some("AERIS_HEADER_SYNTAX".to_string()),
            message: "unterminated header macro invocation; missing closing `)`".to_string(),
        });
        return Some(out);
    };
    let body = &after_open[..end_pos];
    let mut overlay_flag: Option<bool> = None;
    let mut dedicated_group: u8 = 0;

    for (arg_idx, arg) in split_top_level_args(body).into_iter().enumerate() {
        let arg_offset = (arg.as_ptr() as usize).saturating_sub(source.as_ptr() as usize);
        let (line, column) = byte_offset_to_line_col(source, arg_offset);
        if let Some((k, v)) = arg.split_once('=')
            && is_valid_macro_key(k.trim())
        {
            let key = k.trim().to_ascii_lowercase();
            let val_raw = v.trim();
            let unquoted = unquote_string_literal(val_raw);
            let val_str = unquoted.as_deref().unwrap_or(val_raw);
            match key.as_str() {
                "title" | "name" => {
                    if val_str.is_empty() {
                        out.diagnostics.push(StudyDiagnostic {
                            severity: StudyDiagnosticSeverity::Error,
                            line,
                            column,
                            code: Some("AERIS_HEADER_VALUE".to_string()),
                            message: format!("header attribute `{key}` requires a non-empty string"),
                        });
                    } else {
                        out.declared_title = Some(val_str.to_string());
                    }
                }
                "shorttitle" | "short_title" => {
                    if !val_str.is_empty() {
                        out.short_title = Some(val_str.to_string());
                    }
                }
                "overlay" => match val_str.parse::<bool>() {
                    Ok(b) => overlay_flag = Some(b),
                    Err(_) => out.diagnostics.push(StudyDiagnostic {
                        severity: StudyDiagnosticSeverity::Error,
                        line,
                        column,
                        code: Some("AERIS_HEADER_VALUE".to_string()),
                        message: format!("invalid `overlay` value `{val_str}`; expected `true` or `false`"),
                    }),
                },
                "pane_group" => match val_str.parse::<u8>() {
                    Ok(g) => dedicated_group = g,
                    Err(_) => out.diagnostics.push(StudyDiagnostic {
                        severity: StudyDiagnosticSeverity::Error,
                        line,
                        column,
                        code: Some("AERIS_HEADER_VALUE".to_string()),
                        message: format!("invalid `pane_group` value `{val_str}`; expected 0..=255"),
                    }),
                },
                "format" => {
                    out.value_format = Some(match val_str.to_ascii_lowercase().as_str() {
                        "usd" | "usd_compact" | "currency" | "dollar" | "notional" => {
                            aeris_chart_integration::ChartStudyValueFormat::UsdCompact
                        }
                        "volume" | "vol" => aeris_chart_integration::ChartStudyValueFormat::Volume,
                        "percent" | "pct" => {
                            aeris_chart_integration::ChartStudyValueFormat::Percent
                        }
                        "default" | "price" => {
                            aeris_chart_integration::ChartStudyValueFormat::Default
                        }
                        other => {
                            out.diagnostics.push(StudyDiagnostic {
                                severity: StudyDiagnosticSeverity::Warning,
                                line,
                                column,
                                code: Some("AERIS_HEADER_VALUE".to_string()),
                                message: format!("unknown `format` value `{other}`; expected `default`, `usd`, `volume`, or `percent`"),
                            });
                            aeris_chart_integration::ChartStudyValueFormat::Default
                        }
                    });
                }
                "precision" => {
                    if let Ok(p) = val_str.parse::<u8>()
                        && out.value_format.is_none()
                    {
                        out.value_format = Some(
                            aeris_chart_integration::ChartStudyValueFormat::FixedDecimals(
                                p.min(10),
                            ),
                        );
                    }
                }
                "timeframe" => {
                    if !val_str.is_empty() && !val_str.eq_ignore_ascii_case("current") {
                        if let Some(tf) = StudyTimeframe::parse_label(val_str) {
                            out.default_timeframe = Some(tf);
                        } else {
                            out.diagnostics.push(StudyDiagnostic {
                                severity: StudyDiagnosticSeverity::Error,
                                line,
                                column,
                                code: Some("AERIS_HEADER_VALUE".to_string()),
                                message: format!("invalid `timeframe` value `{val_str}`"),
                            });
                        }
                    }
                }
                "calc_on_every_tick" => match val_str.parse::<bool>() {
                    Ok(b) => {
                        out.update_cadence = Some(if b {
                            StudyUpdateCadence::EveryTick
                        } else {
                            StudyUpdateCadence::OnBarClose
                        });
                    }
                    Err(_) => out.diagnostics.push(StudyDiagnostic {
                        severity: StudyDiagnosticSeverity::Error,
                        line,
                        column,
                        code: Some("AERIS_HEADER_VALUE".to_string()),
                        message: format!("invalid `calc_on_every_tick` value `{val_str}`; expected `true` or `false`"),
                    }),
                },
                "calc_mode" => {
                    out.update_cadence = Some(match val_str.to_ascii_lowercase().as_str() {
                        "bar_close" | "on_bar_close" | "close" => StudyUpdateCadence::OnBarClose,
                        "250ms" => StudyUpdateCadence::ThrottledMs(250),
                        "1s" | "1000ms" => StudyUpdateCadence::ThrottledMs(1000),
                        "every_tick" | "tick" => StudyUpdateCadence::EveryTick,
                        other => {
                            out.diagnostics.push(StudyDiagnostic {
                                severity: StudyDiagnosticSeverity::Warning,
                                line,
                                column,
                                code: Some("AERIS_HEADER_VALUE".to_string()),
                                message: format!("unknown `calc_mode` `{other}`; expected `every_tick`, `bar_close`, `250ms`, or `1s`"),
                            });
                            StudyUpdateCadence::EveryTick
                        }
                    });
                }
                "initial_capital" => {
                    if let Ok(cap) = val_str.parse::<f64>()
                        && cap.is_finite()
                        && cap > 0.0
                    {
                        out.strategy_config.initial_capital = cap;
                    } else {
                        out.diagnostics.push(StudyDiagnostic {
                            severity: StudyDiagnosticSeverity::Error,
                            line,
                            column,
                            code: Some("AERIS_HEADER_VALUE".to_string()),
                            message: format!("`initial_capital` must be a positive finite number, got `{val_str}`"),
                        });
                    }
                }
                "commission_bps" => {
                    if let Ok(bps) = val_str.parse::<f64>()
                        && bps.is_finite()
                        && bps >= 0.0
                    {
                        out.strategy_config.commission_bps = bps;
                    }
                }
                "slippage_ticks" => {
                    if let Ok(ticks) = val_str.parse::<f64>()
                        && ticks.is_finite()
                        && ticks >= 0.0
                    {
                        out.strategy_config.slippage_ticks = ticks;
                    }
                }
                "default_qty" => {
                    if let Ok(qty) = val_str.parse::<f64>()
                        && qty.is_finite()
                        && qty > 0.0
                    {
                        out.strategy_config.default_qty = qty;
                    }
                }
                "pyramiding" => {
                    if let Ok(pyr) = val_str.parse::<u16>() {
                        out.strategy_config.pyramiding = pyr;
                    }
                }
                "process_orders_on_close" => match val_str.parse::<bool>() {
                    Ok(b) => out.strategy_config.process_orders_on_close = b,
                    Err(_) => out.diagnostics.push(StudyDiagnostic {
                        severity: StudyDiagnosticSeverity::Error,
                        line,
                        column,
                        code: Some("AERIS_HEADER_VALUE".to_string()),
                        message: format!("invalid `process_orders_on_close` value `{val_str}`; expected `true` or `false`"),
                    }),
                },
                "qty_type" => match val_str.to_ascii_lowercase().as_str() {
                    "fixed" | "cash" | "contracts" => {
                        out.strategy_config.qty_type =
                            aeris_study_sdk::strategy::StrategyQtyType::Fixed;
                    }
                    "percent_of_equity" | "pct_equity" | "percent" => {
                        out.strategy_config.qty_type =
                            aeris_study_sdk::strategy::StrategyQtyType::PercentOfEquity;
                    }
                    other => out.diagnostics.push(StudyDiagnostic {
                        severity: StudyDiagnosticSeverity::Error,
                        line,
                        column,
                        code: Some("AERIS_HEADER_VALUE".to_string()),
                        message: format!("unknown `qty_type` `{other}`; expected `fixed` or `percent_of_equity`"),
                    }),
                },
                "margin_ratio" => {
                    if val_str.eq_ignore_ascii_case("none") {
                        out.strategy_config.margin_ratio = None;
                    } else if let Ok(r) = val_str.parse::<f64>()
                        && r.is_finite()
                        && r > 0.0
                    {
                        out.strategy_config.margin_ratio = Some(r);
                    } else {
                        out.diagnostics.push(StudyDiagnostic {
                            severity: StudyDiagnosticSeverity::Error,
                            line,
                            column,
                            code: Some("AERIS_HEADER_VALUE".to_string()),
                            message: format!("invalid `margin_ratio` `{val_str}`; expected positive ratio or `none`"),
                        });
                    }
                }
                unknown => {
                    out.diagnostics.push(StudyDiagnostic {
                        severity: StudyDiagnosticSeverity::Error,
                        line,
                        column,
                        code: Some("AERIS_HEADER_KEY".to_string()),
                        message: format!("unknown header attribute `{unknown}`"),
                    });
                }
            }
        } else if arg_idx == 0
            && let Some(title) = unquote_string_literal(arg)
            && !title.is_empty()
        {
            out.declared_title = Some(title);
        } else {
            out.diagnostics.push(StudyDiagnostic {
                severity: StudyDiagnosticSeverity::Error,
                line,
                column,
                code: Some("AERIS_HEADER_SYNTAX".to_string()),
                message: format!("unexpected header argument `{arg}`"),
            });
        }
    }

    if let Some(overlay) = overlay_flag {
        out.pane = Some(if overlay {
            StudyPaneTarget::Price
        } else {
            StudyPaneTarget::Dedicated {
                group: dedicated_group,
            }
        });
    }
    Some(out)
}

/// Parses declarative presentation directives from the header comments and `indicator!`/`strategy!`/`library!`
/// header macro of a user study.
#[must_use]
pub(crate) fn parse_study_source_spec(source: &str, default_title: &str) -> ParsedStudySpec {
    parse_study_source_spec_with_diagnostics(source, default_title).0
}

/// Parses declarative presentation directives and collects any malformed header macro or
/// `@directive` diagnostics.
#[must_use]
#[allow(clippy::too_many_lines)]
pub(crate) fn parse_study_source_spec_with_diagnostics(
    source: &str,
    default_title: &str,
) -> (ParsedStudySpec, Vec<StudyDiagnostic>) {
    let script_version = parse_script_version(source);
    let header_macro = parse_header_macro_call(source);
    let mut diagnostics = header_macro
        .as_ref()
        .map_or_default(|m| m.diagnostics.clone());
    let mut kind = header_macro
        .as_ref()
        .map_or(StudyScriptKind::Indicator, |m| m.kind);
    let mut declared_title = header_macro.as_ref().and_then(|m| m.declared_title.clone());
    let short_title = header_macro.as_ref().and_then(|m| m.short_title.clone());
    let mut pane = header_macro
        .as_ref()
        .and_then(|m| m.pane)
        .unwrap_or(StudyPaneTarget::Price);
    let mut default_plot = StudyPlotKind::Line;
    let mut line_width: u32 = 0;
    let mut value_format = header_macro
        .as_ref()
        .and_then(|m| m.value_format)
        .unwrap_or(aeris_chart_integration::ChartStudyValueFormat::Default);
    let default_timeframe = header_macro.as_ref().and_then(|m| m.default_timeframe);
    let mut update_cadence = header_macro
        .as_ref()
        .and_then(|m| m.update_cadence)
        .unwrap_or(StudyUpdateCadence::EveryTick);
    let strategy_config = header_macro.as_ref().map_or_default(|m| m.strategy_config);
    let mut inputs = Vec::new();
    let mut outputs = Vec::new();
    let mut fills = Vec::new();
    let mut levels = Vec::new();
    let mut secondary_requests = Vec::new();
    let mut ltf_requests = Vec::new();
    let mut sessions = Vec::new();
    let mut timezone_override: Option<String> = None;
    let mut capabilities = StudyCapabilities::default();

    for (line_idx, raw_line) in source.lines().take(96).enumerate() {
        let line_no = u32::try_from(line_idx + 1).unwrap_or(u32::MAX);
        let trimmed = raw_line.trim();
        let Some(comment) = trimmed.strip_prefix("//") else {
            continue;
        };
        let content = comment.trim();
        let lower = content.to_ascii_lowercase();
        if let Some(value) = lower.strip_prefix("@pane:") {
            match value.trim() {
                "separate" | "dedicated" | "subpane" | "oscillator" => {
                    pane = StudyPaneTarget::Dedicated { group: 0 };
                }
                "price" | "overlay" => pane = StudyPaneTarget::Price,
                other => diagnostics.push(StudyDiagnostic {
                    severity: StudyDiagnosticSeverity::Warning,
                    line: line_no,
                    column: 1,
                    code: Some("AERIS_DIRECTIVE_VALUE".to_string()),
                    message: format!("unknown `@pane:` value `{other}`"),
                }),
            }
        } else if let Some(value) = lower.strip_prefix("@overlay:") {
            if value.trim() == "false" {
                pane = StudyPaneTarget::Dedicated { group: 0 };
            } else if value.trim() == "true" {
                pane = StudyPaneTarget::Price;
            } else {
                diagnostics.push(StudyDiagnostic {
                    severity: StudyDiagnosticSeverity::Warning,
                    line: line_no,
                    column: 1,
                    code: Some("AERIS_DIRECTIVE_VALUE".to_string()),
                    message: format!(
                        "invalid `@overlay:` value `{}`; expected `true` or `false`",
                        value.trim()
                    ),
                });
            }
        } else if let Some(value) = lower.strip_prefix("@kind:") {
            kind = script_kind_from_str(value.trim());
        } else if lower.starts_with("@title:") {
            let val = content[7..].trim();
            if !val.is_empty() && declared_title.is_none() {
                declared_title = Some(val.to_string());
            }
        } else if let Some(value) = lower.strip_prefix("@plot:") {
            default_plot = parse_plot_kind(value);
        } else if let Some(value) = lower.strip_prefix("@width:") {
            if let Ok(w) = value.trim().parse::<u32>() {
                line_width = w.clamp(1, 4);
            }
        } else if let Some(value) = lower.strip_prefix("@calc:") {
            update_cadence = match value.trim() {
                "bar_close" | "on_bar_close" | "close" => StudyUpdateCadence::OnBarClose,
                "250ms" => StudyUpdateCadence::ThrottledMs(250),
                "1s" | "1000ms" => StudyUpdateCadence::ThrottledMs(1000),
                _ => StudyUpdateCadence::EveryTick,
            };
        } else if lower.starts_with("@input:") && inputs.len() < 32 {
            // Format: // @input: <id> | <int|float|bool|color|choice|source|string|timeframe|session> | <default> | <label> [| key=val ...]
            let body = content[7..].trim();
            let parts: Vec<&str> = body.split('|').map(str::trim).collect();
            if parts.len() >= 3 && !parts[0].is_empty() {
                let id = parts[0];
                let input_kind = parts[1].to_ascii_lowercase();
                let default_raw = parts[2];
                let mut label = id;
                let mut min_raw: Option<&str> = None;
                let mut max_raw: Option<&str> = None;
                let mut step_raw: Option<&str> = None;
                let mut options_raw: Option<&str> = None;
                let mut group_raw: Option<&str> = None;
                let mut tooltip_raw: Option<&str> = None;
                let mut allow_study_output = false;

                for (idx, part) in parts.iter().enumerate().skip(3) {
                    if let Some((k, v)) = part.split_once('=') {
                        let key = k.trim().to_ascii_lowercase();
                        let val = v.trim();
                        match key.as_str() {
                            "min" => min_raw = Some(val),
                            "max" => max_raw = Some(val),
                            "step" => step_raw = Some(val),
                            "options" | "choices" => options_raw = Some(val),
                            "group" => group_raw = Some(val),
                            "tooltip" | "desc" | "description" => tooltip_raw = Some(val),
                            "allow_study_output" | "study_output" => {
                                allow_study_output = val.eq_ignore_ascii_case("true");
                            }
                            _ => {}
                        }
                    } else if part.eq_ignore_ascii_case("allow_study_output") {
                        allow_study_output = true;
                    } else if idx == 3 && !part.is_empty() {
                        label = part;
                    }
                }

                let mut builder = match input_kind.as_str() {
                    "int" | "integer" => default_raw.parse::<i64>().ok().map(|val| {
                        StudySettingBuilder::integer(id, val).integer_bounds(
                            min_raw.and_then(|s| s.parse::<i64>().ok()),
                            max_raw.and_then(|s| s.parse::<i64>().ok()),
                            step_raw.and_then(|s| s.parse::<i64>().ok()),
                        )
                    }),
                    "float" | "decimal" | "f64" => parse_decimal_literal(default_raw).map(|dec| {
                        StudySettingBuilder::decimal(id, dec).decimal_bounds(
                            min_raw.and_then(parse_decimal_literal),
                            max_raw.and_then(parse_decimal_literal),
                            step_raw.and_then(parse_decimal_literal),
                        )
                    }),
                    "bool" | "boolean" => default_raw
                        .parse::<bool>()
                        .ok()
                        .map(|b| StudySettingBuilder::boolean(id, b)),
                    "color" => parse_hex_study_color(default_raw)
                        .map(|c| StudySettingBuilder::color(id, c)),
                    "choice" | "select" | "options" => {
                        let opts: Vec<StudySettingChoiceOption> = options_raw.map_or_else(
                            || {
                                vec![StudySettingChoiceOption {
                                    identifier: default_raw.to_string(),
                                    label: default_raw.to_string(),
                                }]
                            },
                            |raw| {
                                raw.split(',')
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(|s| StudySettingChoiceOption {
                                        identifier: s.to_string(),
                                        label: s.to_string(),
                                    })
                                    .collect()
                            },
                        );
                        if opts.is_empty() {
                            None
                        } else {
                            Some(StudySettingBuilder::choice(id, default_raw, opts))
                        }
                    }
                    "source" | "src" => parse_study_source_literal(default_raw)
                        .map(|src| StudySettingBuilder::source(id, src, allow_study_output)),
                    "string" | "text" | "str" => Some(StudySettingBuilder::text(id, default_raw)),
                    "timeframe" | "tf" => StudyTimeframe::parse_label(default_raw)
                        .map(|tf| StudySettingBuilder::timeframe(id, tf, true)),
                    "session" => StudySession::parse_label(default_raw)
                        .map(|sess| StudySettingBuilder::session(id, sess)),
                    _ => None,
                };
                if let Some(mut b) = builder.take() {
                    b = b.label(label);
                    if let Some(group) = group_raw.filter(|g| !g.is_empty()) {
                        b = b.group(group);
                    }
                    if let Some(tooltip) = tooltip_raw.filter(|t| !t.is_empty()) {
                        b = b.description(tooltip);
                    }
                    let built = b.build();
                    if let Err(err) = StudySettings::defaults(std::slice::from_ref(&built)) {
                        diagnostics.push(StudyDiagnostic {
                            severity: StudyDiagnosticSeverity::Error,
                            line: line_no,
                            column: 1,
                            code: Some("AERIS_INPUT_DEFAULT".to_string()),
                            message: format!(
                                "invalid default `{default_raw}` for `@input: {id}` ({err}; check min/max/step or options)"
                            ),
                        });
                    }
                    inputs.push(built);
                }
            }
        } else if lower.starts_with("@output:") && outputs.len() < 32 {
            let body = content[8..].trim();
            let parts: Vec<&str> = body.split('|').map(str::trim).collect();
            if let Some(id) = parts.first().filter(|s| !s.is_empty()) {
                let title = parts
                    .get(1)
                    .filter(|s| !s.is_empty())
                    .copied()
                    .unwrap_or(id);
                let plot = parts
                    .get(2)
                    .map_or(default_plot, |raw| parse_plot_kind(raw));
                let mut color = parts
                    .get(3)
                    .filter(|raw| parse_hex_study_color(raw).is_some())
                    .map(|raw| (*raw).to_string());
                let mut out_width = None;
                let mut presentation = StudyOutputPresentation::default();
                for part in parts.iter().skip(3) {
                    if let Some((k, v)) = part.split_once('=') {
                        let key = k.trim().to_ascii_lowercase();
                        let val = v.trim();
                        match key.as_str() {
                            "color" => {
                                if parse_hex_study_color(val).is_some() {
                                    color = Some(val.to_string());
                                }
                            }
                            "linewidth" | "width" => {
                                if let Ok(w) = val.parse::<u32>() {
                                    let clamped = w.clamp(1, 6);
                                    out_width = Some(clamped);
                                    presentation.line_width =
                                        Some(u8::try_from(clamped).unwrap_or(2));
                                }
                            }
                            "linestyle" | "style" => {
                                presentation.line_style = Some(parse_line_style(val));
                            }
                            "offset" => {
                                if let Ok(off) = val.parse::<i32>() {
                                    presentation.bar_offset = off.clamp(-500, 500);
                                }
                            }
                            "histbase" => {
                                if let Ok(hb) = val.parse::<f64>()
                                    && hb.is_finite()
                                {
                                    presentation.histbase = Some(hb);
                                }
                            }
                            "precision" => {
                                if let Ok(p) = val.parse::<u8>() {
                                    presentation.precision = Some(p.min(10));
                                }
                            }
                            "priceline" => {
                                if let Ok(b) = val.parse::<bool>() {
                                    presentation.price_line_visible = Some(b);
                                }
                            }
                            "lastvalue" => {
                                if let Ok(b) = val.parse::<bool>() {
                                    presentation.last_value_visible = Some(b);
                                }
                            }
                            _ => {}
                        }
                    }
                }
                outputs.push(ParsedStudyOutputSpec {
                    identifier: (*id).to_string(),
                    title: title.to_string(),
                    plot,
                    color,
                    line_width: out_width,
                    presentation,
                });
            }
        } else if lower.starts_with("@fill:") && fills.len() < 16 {
            let body = content[6..].trim();
            let parts: Vec<&str> = body.split('|').map(str::trim).collect();
            if parts.len() >= 2 {
                let pair: Vec<&str> = parts[0].split(',').map(str::trim).collect();
                if pair.len() == 2
                    && let (Ok(first), Ok(second), Some(color)) = (
                        pair[0].parse::<usize>(),
                        pair[1].parse::<usize>(),
                        parse_hex_study_color(parts[1]),
                    )
                {
                    let mut bottom_color = None;
                    for extra in parts.iter().skip(2) {
                        if let Some(raw_bottom) = extra
                            .split_once('=')
                            .filter(|(k, _)| k.trim().eq_ignore_ascii_case("bottom"))
                            .map(|(_, v)| v.trim())
                        {
                            bottom_color = parse_hex_study_color(raw_bottom);
                        } else if bottom_color.is_none() {
                            bottom_color = parse_hex_study_color(extra);
                        }
                    }
                    fills.push((
                        StudyFillSpec {
                            first_output_index: first,
                            second_output_index: second,
                            color,
                        },
                        bottom_color,
                    ));
                }
            }
        } else if lower.starts_with("@level:") && levels.len() < 16 {
            // Format: // @level: <price> | <title> | <solid|dashed|dotted> | <#RRGGBBAA>
            let body = content[7..].trim();
            let parts: Vec<&str> = body.split('|').map(str::trim).collect();
            if let Some(value) = parts.first().and_then(|s| parse_decimal_literal(s)) {
                let title = parts
                    .get(1)
                    .filter(|s| !s.is_empty())
                    .map(|s| (*s).to_string());
                let style = parts
                    .get(2)
                    .map_or(StudyLineStyle::Dashed, |s| parse_line_style(s));
                let color = parts
                    .get(3)
                    .and_then(|s| parse_hex_study_color(s))
                    .unwrap_or(StudyColor {
                        r: 148,
                        g: 163,
                        b: 184,
                        a: 180,
                    });
                levels.push(StudyLevelSpec {
                    value,
                    color,
                    style,
                    title,
                });
            }
        } else if lower.starts_with("@request_tf:")
            && secondary_requests.len() < MAX_WASM_SECONDARY_SERIES
        {
            // Format: // @request_tf: <alias> | <timeframe> [| confirmed|forming] [| carry|gaps]
            let body = content[12..].trim();
            let parts: Vec<&str> = body.split('|').map(str::trim).collect();
            if parts.len() >= 2
                && !parts[0].is_empty()
                && let Some(tf) = StudyTimeframe::parse_label(parts[1])
            {
                let confirmation = parts.get(2).map(|s| s.to_ascii_lowercase()).map_or(
                    StudyMtfConfirmation::ConfirmedOnly,
                    |s| {
                        if s == "forming" || s == "latest" {
                            StudyMtfConfirmation::LatestIncludingForming
                        } else {
                            StudyMtfConfirmation::ConfirmedOnly
                        }
                    },
                );
                let gaps = parts.get(3).map(|s| s.to_ascii_lowercase()).map_or(
                    StudyMtfGapPolicy::CarryForward,
                    |s| {
                        if s == "gaps" || s == "gaps_on" {
                            StudyMtfGapPolicy::Gaps
                        } else {
                            StudyMtfGapPolicy::CarryForward
                        }
                    },
                );
                secondary_requests.push(ParsedSecondaryRequest {
                    alias: parts[0].to_string(),
                    symbol: None,
                    timeframe: tf,
                    confirmation,
                    gaps,
                });
            }
        } else if lower.starts_with("@request_symbol:")
            && secondary_requests.len() < MAX_WASM_SECONDARY_SERIES
        {
            // Format: // @request_symbol: <alias> | <symbol> [| <timeframe>]
            let body = content[16..].trim();
            let parts: Vec<&str> = body.split('|').map(str::trim).collect();
            if parts.len() >= 2 && !parts[0].is_empty() && !parts[1].is_empty() {
                let tf = parts
                    .get(2)
                    .and_then(|s| StudyTimeframe::parse_label(s))
                    .unwrap_or(StudyTimeframe::CurrentChart);
                secondary_requests.push(ParsedSecondaryRequest {
                    alias: parts[0].to_string(),
                    symbol: Some(parts[1].to_string()),
                    timeframe: tf,
                    confirmation: StudyMtfConfirmation::ConfirmedOnly,
                    gaps: StudyMtfGapPolicy::CarryForward,
                });
            }
        } else if lower.starts_with("@request_ltf:") && ltf_requests.len() < 4 {
            let body = content[13..].trim();
            let parts: Vec<&str> = body.split('|').map(str::trim).collect();
            if parts.len() >= 2
                && !parts[0].is_empty()
                && let Some(tf) = StudyTimeframe::parse_label(parts[1])
            {
                ltf_requests.push(ParsedSecondaryRequest {
                    alias: parts[0].to_string(),
                    symbol: None,
                    timeframe: tf,
                    confirmation: StudyMtfConfirmation::ConfirmedOnly,
                    gaps: StudyMtfGapPolicy::CarryForward,
                });
            }
        } else if lower.starts_with("@session:") && sessions.len() < 8 {
            let body = content[9..].trim();
            if let Some(sess) = StudySession::parse_label(body) {
                sessions.push(sess);
            }
        } else if lower.starts_with("@timezone:") {
            let tz = content[10..].trim();
            if !tz.is_empty() {
                timezone_override = Some(tz.to_string());
            }
        } else if let Some(val) = lower.strip_prefix("@format:") {
            value_format = match val.trim() {
                "usd" | "usd_compact" | "currency" | "dollar" | "notional" => {
                    aeris_chart_integration::ChartStudyValueFormat::UsdCompact
                }
                "volume" | "vol" => aeris_chart_integration::ChartStudyValueFormat::Volume,
                "percent" | "pct" => aeris_chart_integration::ChartStudyValueFormat::Percent,
                _ => aeris_chart_integration::ChartStudyValueFormat::Default,
            };
        } else if let Some(val) = lower.strip_prefix("@require:") {
            for token in val.split(',').map(str::trim).filter(|t| !t.is_empty()) {
                match token {
                    "order_flow" | "orderflow" | "trades" => {
                        capabilities.set(StudyCapabilities::ORDER_FLOW);
                    }
                    "footprint" | "footprints" => capabilities.set(StudyCapabilities::FOOTPRINT),
                    "quotes" | "depth" | "book" => {
                        capabilities.set(StudyCapabilities::QUOTES_DEPTH);
                    }
                    "open_interest" | "openinterest" | "oi" => {
                        capabilities.set(StudyCapabilities::OPEN_INTEREST);
                    }
                    "liquidations" | "liquidation" | "liq" => {
                        capabilities.set(StudyCapabilities::LIQUIDATIONS);
                    }
                    other => diagnostics.push(StudyDiagnostic {
                        severity: StudyDiagnosticSeverity::Warning,
                        line: line_no,
                        column: 1,
                        code: Some("AERIS_DIRECTIVE_VALUE".to_string()),
                        message: format!("unknown `@require:` capability `{other}`"),
                    }),
                }
            }
        }
    }

    if outputs.is_empty() {
        outputs.push(ParsedStudyOutputSpec {
            identifier: "value".to_string(),
            title: declared_title
                .clone()
                .unwrap_or_else(|| default_title.to_string()),
            plot: default_plot,
            color: None,
            line_width: None,
            presentation: StudyOutputPresentation::default(),
        });
    }
    let output_count = outputs.len();
    fills.retain(|(f, _)| {
        f.first_output_index < output_count
            && f.second_output_index < output_count
            && f.first_output_index != f.second_output_index
    });

    if !inputs
        .iter()
        .any(|s| s.identifier == STUDY_UPDATE_MODE_SETTING_ID)
    {
        inputs.push(
            StudySettingBuilder::choice(
                STUDY_UPDATE_MODE_SETTING_ID,
                "default",
                vec![
                    StudySettingChoiceOption {
                        identifier: "default".to_string(),
                        label: "Script default".to_string(),
                    },
                    StudySettingChoiceOption {
                        identifier: "every_tick".to_string(),
                        label: "Every tick".to_string(),
                    },
                    StudySettingChoiceOption {
                        identifier: "bar_close".to_string(),
                        label: "On bar close".to_string(),
                    },
                    StudySettingChoiceOption {
                        identifier: "250ms".to_string(),
                        label: "Throttled (250ms)".to_string(),
                    },
                    StudySettingChoiceOption {
                        identifier: "1s".to_string(),
                        label: "Throttled (1s)".to_string(),
                    },
                ],
            )
            .label("Update mode")
            .group("Calculation")
            .description("Overrides how often this study recalculates on live market ticks")
            .build(),
        );
    }

    capabilities.set_if(
        StudyCapabilities::PER_POINT_COLORS,
        source.lines().any(|line| {
            let code = line.split("//").next().unwrap_or("");
            code.contains("set_plot_color") || code.contains("plot_color(")
        }),
    );
    capabilities.set_if(
        StudyCapabilities::VIEWPORT,
        source.lines().any(|line| {
            let code = line.split("//").next().unwrap_or("");
            code.contains("visible_range")
                || code.contains("theme::")
                || code.contains("contrast_text(")
                || code.contains("viewport::")
        }),
    );

    (
        ParsedStudySpec {
            script_version,
            kind,
            declared_title,
            short_title,
            pane,
            line_width,
            value_format,
            default_timeframe,
            update_cadence,
            strategy_config,
            inputs,
            outputs,
            fills,
            levels,
            secondary_requests,
            ltf_requests,
            sessions,
            timezone_override,
            capabilities,
        },
        diagnostics,
    )
}

/// Builds a `NativeStudyRegistration` from persisted chart settings and an already-loaded
/// compiled WASM module + parsed declarative spec, avoiding disk I/O and WASM re-instantiation.
#[must_use]
pub(crate) fn build_wasm_study_registration_from_state(
    state: &WorkspaceChartStudyState,
    current_series: &BarSeriesKey,
    spec: &ParsedStudySpec,
    compiled: CompiledWasmStudy,
    telemetry_sink: Option<WasmStudyTelemetrySink>,
) -> NativeStudyRegistration {
    let mut overrides = BTreeMap::new();
    for setting in &state.settings {
        if let Some(val) = setting.value.as_ref()
            && let Ok(parsed) = super::workspace_surface::runtime_study_setting_value(val)
        {
            overrides.insert(setting.identifier.clone(), parsed);
        }
    }
    build_wasm_study_registration_with_telemetry(
        &state.identifier,
        current_series,
        spec,
        overrides,
        compiled,
        telemetry_sink,
    )
}

/// Builds a `NativeStudyRegistration` for a compiled sandboxed WASM study with an optional
/// bounded telemetry sink so the Study Editor Console displays live fuel, timing, and `log_*` output.
#[must_use]
#[allow(clippy::too_many_lines)]
pub(crate) fn build_wasm_study_registration_with_telemetry(
    identifier: &str,
    series: &BarSeriesKey,
    spec: &ParsedStudySpec,
    overrides: BTreeMap<String, StudySettingValue>,
    compiled: CompiledWasmStudy,
    telemetry_sink: Option<WasmStudyTelemetrySink>,
) -> NativeStudyRegistration {
    let mut primary_streams = StreamRequirements::BARS;
    if spec.capabilities.requires_trades() {
        primary_streams = primary_streams.with(MarketStream::Trades);
    }
    if spec.capabilities.has(StudyCapabilities::QUOTES_DEPTH) {
        primary_streams = primary_streams
            .with(MarketStream::Quotes)
            .with(MarketStream::Depth);
    }
    let mut builder = StudyDefinitionBuilder::new(identifier)
        .market(series.clone(), primary_streams)
        .invalidation(StudyInvalidationPolicy::FromFirstChanged);

    let mut secondary_specs = Vec::new();
    let effective_secondaries: Vec<ParsedSecondaryRequest> = if spec.secondary_requests.is_empty() {
        spec.default_timeframe.map_or_default(|tf| {
            vec![ParsedSecondaryRequest {
                alias: "_script_tf".to_string(),
                symbol: None,
                timeframe: tf,
                confirmation: StudyMtfConfirmation::ConfirmedOnly,
                gaps: StudyMtfGapPolicy::CarryForward,
            }]
        })
    } else {
        spec.secondary_requests.clone()
    };
    for req in effective_secondaries.iter().take(MAX_WASM_SECONDARY_SERIES) {
        let mut sec_series = series.clone();
        sec_series.period = req.timeframe.resolve(series.period);
        if let Some(sym) = &req.symbol {
            if let Some((prov, inst)) = sym.split_once('/') {
                sec_series.provider_id = prov.trim().to_string();
                sec_series.instrument_id = inst.trim().to_string();
            } else {
                sec_series.instrument_id = sym.trim().to_string();
            }
        }
        builder = builder.market(sec_series, StreamRequirements::BARS);
        secondary_specs.push(WasmSecondaryRequestSpec {
            confirmation: req.confirmation,
            gaps: req.gaps,
        });
    }

    let mut ltf_count = 0usize;
    for req in spec.ltf_requests.iter().take(4) {
        let mut ltf_series = series.clone();
        ltf_series.period = req.timeframe.resolve(series.period);
        builder = builder.market(ltf_series, StreamRequirements::BARS);
        ltf_count += 1;
    }

    let source_dep_indices = Vec::new();
    for input in &spec.inputs {
        builder = builder.setting(input.clone());
    }

    let study_legend_title = spec
        .short_title
        .as_deref()
        .or(spec.declared_title.as_deref())
        .filter(|t| !t.trim().is_empty());
    let mut output_presentations = Vec::new();
    for (idx, out) in spec.outputs.iter().enumerate() {
        // Output 0 carries the study's legend row title (`shorttitle` / `title`); subsequent
        // outputs carry their own declared `@output:` name so each price-axis name chip names
        // the line it belongs to instead of repeating the study title.
        let output_title = if idx == 0 {
            study_legend_title.unwrap_or(&out.title)
        } else if !out.title.trim().is_empty() {
            &out.title
        } else {
            study_legend_title.unwrap_or(&out.title)
        };
        let mut out_builder =
            StudyOutputBuilder::new(&out.identifier, output_title, out.plot).pane(spec.pane);
        if study_legend_title.is_some() || spec.outputs.len() > 1 {
            out_builder = out_builder.legend_label(&out.title);
        }
        if spec.capabilities.has(StudyCapabilities::PER_POINT_COLORS) {
            out_builder = out_builder.point_style(StudyPointStyle::PerPoint);
        }
        builder = builder.output(out_builder.build());
        if out.presentation != StudyOutputPresentation::default() {
            output_presentations.push((idx, out.presentation));
        }
    }

    let definition = builder.build();
    let settings = StudySettings::with_overrides(&definition.settings, overrides)
        .or_else(|_| StudySettings::defaults(&definition.settings))
        .unwrap_or_default();
    let update_cadence = match settings.get(STUDY_UPDATE_MODE_SETTING_ID) {
        Some(StudySettingValue::Choice(mode)) => match mode.as_str() {
            "every_tick" => StudyUpdateCadence::EveryTick,
            "bar_close" => StudyUpdateCadence::OnBarClose,
            "250ms" => StudyUpdateCadence::ThrottledMs(250),
            "1s" => StudyUpdateCadence::ThrottledMs(1000),
            _ => spec.update_cadence,
        },
        _ => spec.update_cadence,
    };
    let param_identifiers: Vec<String> = spec.inputs.iter().map(|s| s.identifier.clone()).collect();
    let program_digest = Some(compiled.program_digest());
    NativeStudyRegistration {
        settings,
        definition,
        program: compiled.into_native_program_with_runtime_spec(WasmStudyRuntimeSpec {
            output_count: spec.outputs.len(),
            param_identifiers,
            secondary_specs,
            ltf_count,
            source_dep_indices,
            sessions: spec.sessions.clone(),
            timezone_override: spec.timezone_override.clone(),
            include_order_flow: spec.capabilities.has(StudyCapabilities::ORDER_FLOW),
            include_footprint: spec.capabilities.has(StudyCapabilities::FOOTPRINT),
            include_quotes_depth: spec.capabilities.has(StudyCapabilities::QUOTES_DEPTH),
            include_open_interest: spec.capabilities.has(StudyCapabilities::OPEN_INTEREST),
            include_liquidations: spec.capabilities.has(StudyCapabilities::LIQUIDATIONS),
            uses_viewport: spec.capabilities.has(StudyCapabilities::VIEWPORT),
            program_digest,
            update_cadence,
            optional_secondary_inputs: true,
            fills: spec.fills.clone(),
            levels: spec.levels.clone(),
            output_presentations,
            strategy_config: spec.strategy_config,
            limits: StudySandboxLimits::default(),
            telemetry_sink,
        }),
    }
}

/// Computes the canonical lowercase SHA-256 hex digest of an arbitrary byte slice.
#[must_use]
pub(crate) fn bytes_sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(&mut out, "{byte:02x}").ok();
    }
    out
}

/// Computes the canonical lowercase SHA-256 hex digest of a Rust source string.
#[must_use]
pub(crate) fn source_sha256_hex(source: &str) -> String {
    bytes_sha256_hex(source.as_bytes())
}

/// Static pre-compile sandbox-policy check producing exact `line:column` diagnostics.
///
/// Rejects ambient OS access (`unsafe`, filesystem, network, subprocess, environment,
/// wall-clock system time, compile-time file inclusion) before invoking any toolchain.
#[must_use]
pub(crate) fn validate_study_source_static(source: &str) -> Vec<StudyDiagnostic> {
    const FORBIDDEN_PATTERNS: [(&str, &str, &str); 8] = [
        (
            "unsafe",
            "AERIS_NO_UNSAFE",
            "`unsafe` blocks are prohibited in sandboxed user studies",
        ),
        (
            "std::fs",
            "AERIS_NO_FS",
            "filesystem access (`std::fs`) is denied in sandboxed studies",
        ),
        (
            "std::net",
            "AERIS_NO_NET",
            "network access (`std::net`) is denied in sandboxed studies",
        ),
        (
            "std::process",
            "AERIS_NO_PROC",
            "subprocess access (`std::process`) is denied in sandboxed studies",
        ),
        (
            "std::env",
            "AERIS_NO_ENV",
            "environment access (`std::env`) is denied in sandboxed studies",
        ),
        (
            "SystemTime",
            "AERIS_NO_WALL_CLOCK",
            "use `ctx.meta().evaluation_time_unix_nanos` instead of `SystemTime`",
        ),
        (
            "include_bytes!",
            "AERIS_NO_INCLUDE",
            "`include_bytes!` is denied in sandboxed studies",
        ),
        (
            "include_str!",
            "AERIS_NO_INCLUDE",
            "`include_str!` is denied in sandboxed studies",
        ),
    ];

    let mut diagnostics = Vec::new();
    let script_version = parse_script_version(source);
    if script_version == 0 || script_version > CURRENT_AERIS_SCRIPT_VERSION {
        diagnostics.push(StudyDiagnostic {
            severity: StudyDiagnosticSeverity::Error,
            line: 1,
            column: 1,
            code: Some("AERIS_UNSUPPORTED_SCRIPT_VERSION".to_string()),
            message: format!(
                "unsupported script version `//@version={script_version}`; supported versions are 1..={CURRENT_AERIS_SCRIPT_VERSION}"
            ),
        });
    }
    if let Err(error) = validate_study_source(source) {
        diagnostics.push(StudyDiagnostic {
            severity: StudyDiagnosticSeverity::Error,
            line: 1,
            column: 1,
            code: Some("AERIS_SOURCE_BOUNDS".to_string()),
            message: format!("source failed bounds validation: {error:?}"),
        });
        return diagnostics;
    }

    for (line_idx, raw_line) in source.lines().enumerate() {
        let code = raw_line.split("//").next().unwrap_or("");
        for (pattern, code_id, message) in FORBIDDEN_PATTERNS {
            if let Some(byte_col) = code.find(pattern) {
                if diagnostics.len() >= MAXIMUM_STUDY_DIAGNOSTICS {
                    return diagnostics;
                }
                diagnostics.push(StudyDiagnostic {
                    severity: StudyDiagnosticSeverity::Error,
                    line: u32::try_from(line_idx + 1).unwrap_or(u32::MAX),
                    column: u32::try_from(byte_col + 1).unwrap_or(u32::MAX),
                    code: Some(code_id.to_string()),
                    message: message.to_string(),
                });
            }
        }
    }
    let (_, directive_diags) = parse_study_source_spec_with_diagnostics(source, "");
    for diag in directive_diags {
        if diagnostics.len() >= MAXIMUM_STUDY_DIAGNOSTICS {
            break;
        }
        if diag.severity == StudyDiagnosticSeverity::Error {
            diagnostics.push(diag);
        }
    }
    diagnostics
}

/// Durable file-system owner for user-authored study projects under one data root.
#[derive(Clone, Debug)]
pub(crate) struct StudyProjectStore {
    root: PathBuf,
}

impl StudyProjectStore {
    #[must_use]
    pub(crate) fn new(data_root: &Path) -> Self {
        Self {
            root: data_root.join(PROJECTS_DIR_NAME),
        }
    }

    /// Loads all valid projects from disk up to [`MAXIMUM_USER_STUDY_PROJECTS`].
    ///
    /// One malformed or corrupt project directory is skipped and reported in the returned
    /// warnings vector without blocking unrelated valid projects.
    pub(crate) fn load_library(&self) -> (StudyProjectLibrary, Vec<String>) {
        let mut library = StudyProjectLibrary::new();
        let mut warnings = Vec::new();
        let Ok(entries) = fs::read_dir(&self.root) else {
            return (library, warnings);
        };
        let mut dirs: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .collect();
        dirs.sort();

        for dir in dirs {
            if library.len() >= MAXIMUM_USER_STUDY_PROJECTS {
                warnings.push(format!(
                    "study project library reached maximum of {MAXIMUM_USER_STUDY_PROJECTS} projects"
                ));
                break;
            }
            match load_one_project(&dir) {
                Ok(project) => {
                    if let Err(err) = library.insert_loaded(project) {
                        warnings.push(format!("skipped study in {}: {err:?}", dir.display()));
                    }
                }
                Err(detail) => warnings.push(detail),
            }
        }
        (library, warnings)
    }

    /// Atomically persists one validated study project to `<root>/<identifier>/`.
    ///
    /// # Errors
    /// Returns an error if validation fails or disk I/O fails.
    pub(crate) fn save_project(&self, project: &StudyProject) -> Result<(), String> {
        project
            .manifest
            .validate()
            .map_err(|error| format!("invalid project manifest: {error:?}"))?;
        validate_study_source(&project.source)
            .map_err(|error| format!("invalid project source: {error:?}"))?;
        if let Some(last_good) = &project.last_good_source {
            validate_study_source(last_good)
                .map_err(|error| format!("invalid last-good source: {error:?}"))?;
        }
        let dir = self.project_dir(&project.manifest.identifier)?;
        fs::create_dir_all(&dir).map_err(|error| format!("create project dir failed: {error}"))?;

        let stored = StoredManifest::from(&project.manifest);
        let manifest_json = serde_json::to_string_pretty(&stored)
            .map_err(|error| format!("serialize manifest failed: {error}"))?;
        atomic_write(&dir.join(MANIFEST_FILE_NAME), manifest_json.as_bytes())?;
        atomic_write(&dir.join(SOURCE_FILE_NAME), project.source.as_bytes())?;
        if let Some(last_good) = &project.last_good_source {
            atomic_write(&dir.join(LAST_GOOD_FILE_NAME), last_good.as_bytes())?;
        }
        Ok(())
    }

    /// Atomically saves the last-known-good compiled `.wasm` artifact for `identifier`
    /// and records its cache receipt under `.artifact_cache/`.
    pub(crate) fn save_last_good_wasm(
        &self,
        identifier: &str,
        source_sha256: &str,
        toolchain_identity: &str,
        wasm_bytes: &[u8],
    ) -> Result<(), String> {
        let dir = self.project_dir(identifier)?;
        fs::create_dir_all(&dir).map_err(|error| format!("create project dir failed: {error}"))?;
        atomic_write(&dir.join(LAST_GOOD_WASM_FILE_NAME), wasm_bytes)?;

        let cache_dir = self.root.join(ARTIFACT_CACHE_DIR_NAME);
        if fs::create_dir_all(&cache_dir).is_ok() {
            let key =
                StudyArtifactCacheKey::for_host(toolchain_identity, source_sha256, source_sha256);
            let stored = StoredCacheKey {
                policy_version: STUDY_TOOLCHAIN_POLICY_VERSION,
                sdk_compatibility_epoch: key.sdk_compatibility_epoch,
                sandbox_abi_version: STUDY_SANDBOX_ABI_VERSION,
                toolchain_identity: key.toolchain_identity.clone(),
                target_triple: key.target_triple.clone(),
                source_sha256: key.source_sha256.clone(),
                lockfile_sha256: key.lockfile_sha256.clone(),
            };
            let slug = key.cache_slug();
            let _ = atomic_write(&cache_dir.join(format!("{slug}.wasm")), wasm_bytes).ok();
            if let Ok(json) = serde_json::to_string_pretty(&stored) {
                let _ = atomic_write(&cache_dir.join(format!("{slug}.json")), json.as_bytes()).ok();
            }
        }
        Ok(())
    }

    /// Loads the persisted `last_good.wasm` artifact for `identifier`, if present.
    pub(crate) fn load_last_good_wasm(&self, identifier: &str) -> Result<Option<Vec<u8>>, String> {
        let dir = self.project_dir(identifier)?;
        let path = dir.join(LAST_GOOD_WASM_FILE_NAME);
        if !path.exists() {
            return Ok(None);
        }
        fs::read(&path)
            .map(Some)
            .map_err(|error| format!("read last_good.wasm failed: {error}"))
    }

    /// Saves edited `source` for `identifier` and syncs code-declared `title`, `shorttitle`,
    /// `kind`, and `script_version` into `manifest.json` immediately so the Indicators menu
    /// reflects the script right away.
    #[cfg(test)]
    pub(crate) fn save_source_with_manifest_sync(
        &self,
        identifier: &str,
        fallback_name: &str,
        source: &str,
    ) -> Result<StudyProject, String> {
        let dir = self.project_dir(identifier)?;
        let mut project = if dir.join(MANIFEST_FILE_NAME).exists() {
            load_one_project(&dir)?
        } else {
            let manifest = StudyProjectManifest {
                manifest_version: aeris_study_sdk::project::STUDY_PROJECT_MANIFEST_VERSION,
                identifier: identifier.to_string(),
                name: fallback_name.to_string(),
                short_title: None,
                script_version: CURRENT_AERIS_SCRIPT_VERSION,
                kind: StudyScriptKind::Indicator,
                favorite: false,
                sdk_compatibility_epoch: aeris_study_sdk::STUDY_SDK_COMPATIBILITY_EPOCH,
                implementation_revision: 1,
                capabilities: BTreeSet::from([StudyProjectCapability::MarketBars]),
                last_good_source_sha256: None,
                last_good_artifact_sha256: None,
                cloud: None,
            };
            StudyProject {
                manifest,
                source: source.to_string(),
                last_good_source: None,
                diagnostics: Vec::new(),
            }
        };
        let parsed = parse_study_source_spec(source, &project.manifest.name);
        if let Some(title) = parsed.declared_title
            && !title.is_empty()
        {
            project.manifest.name = title;
        }
        project.manifest.short_title = parsed.short_title;
        project.manifest.script_version = parsed.script_version;
        project.manifest.kind = parsed.kind;
        project.source = source.to_string();
        self.save_project(&project)?;
        Ok(project)
    }

    /// Toggles the `favorite` flag in `manifest.json` for `identifier` and returns the new state.
    pub(crate) fn toggle_favorite(&self, identifier: &str) -> Result<bool, String> {
        let dir = self.project_dir(identifier)?;
        let mut project = load_one_project(&dir)?;
        project.manifest.favorite = !project.manifest.favorite;
        let next = project.manifest.favorite;
        self.save_project(&project)?;
        Ok(next)
    }

    /// Lists all valid non-library user script manifests on disk, sorted by display name.
    #[must_use]
    pub(crate) fn list_menu_scripts(&self) -> Vec<StudyProjectManifest> {
        let Ok(entries) = fs::read_dir(&self.root) else {
            return Vec::new();
        };
        let mut dirs: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .collect();
        dirs.sort();
        let mut out = Vec::new();
        for dir in dirs {
            if out.len() >= MAXIMUM_USER_STUDY_PROJECTS {
                break;
            }
            if let Ok(manifest) = load_one_manifest(&dir)
                && manifest.kind != StudyScriptKind::Library
            {
                out.push(manifest);
            }
        }
        out.sort_by(|a, b| {
            b.favorite.cmp(&a.favorite).then_with(|| {
                a.name
                    .to_ascii_lowercase()
                    .cmp(&b.name.to_ascii_lowercase())
            })
        });
        out
    }

    /// Loads a user study's compiled WASM artifact and parsed declarative spec from disk.
    pub(crate) fn load_compiled_wasm_study(
        &self,
        identifier: &str,
    ) -> Result<(CompiledWasmStudy, ParsedStudySpec), String> {
        if identifier.starts_with("builtin.") {
            return Err("reserved built-in identifier cannot restore from user wasm store".into());
        }
        let Some(wasm_bytes) = self.load_last_good_wasm(identifier)? else {
            return Err(format!(
                "no compiled wasm artifact found for user study `{identifier}`",
            ));
        };
        let compiled = CompiledWasmStudy::from_bytes(&wasm_bytes, StudySandboxLimits::default())
            .map_err(|err| format!("sandbox wasm validation failed: {err}"))?;
        let loaded_project = self
            .project_dir(identifier)
            .ok()
            .and_then(|dir| load_one_project(&dir).ok());
        let display_name = loaded_project
            .as_ref()
            .map_or_else(|| identifier.to_owned(), |p| p.manifest.name.clone());
        let source_text = loaded_project
            .as_ref()
            .map_or("", |p| p.last_good_source.as_deref().unwrap_or(&p.source));
        let spec = parse_study_source_spec(source_text, &display_name);
        Ok((compiled, spec))
    }

    /// Loads one project's manifest from disk without scanning the entire library.
    pub(crate) fn load_project_manifest(&self, identifier: &str) -> Option<StudyProjectManifest> {
        let dir = self.project_dir(identifier).ok()?;
        load_one_manifest(&dir).ok()
    }

    /// Records cloud publication metadata onto an existing local project's `manifest.json`.
    pub(crate) fn record_cloud_publish(
        &self,
        identifier: &str,
        summary: &aeris_account_runtime::CloudScriptSummary,
    ) -> Result<StudyProject, String> {
        let dir = self.project_dir(identifier)?;
        let mut project = load_one_project(&dir)?;
        project.manifest.name.clone_from(&summary.name);
        project
            .manifest
            .short_title
            .clone_from(&summary.short_title);
        project.manifest.cloud = Some(CloudStudyOrigin {
            cloud_id: summary.script_id.clone(),
            publisher_id: summary.publisher_id.clone(),
            publisher_name: summary.publisher_name.clone(),
            official: summary.official,
            visibility: CloudStudyVisibility::from_str_id(&summary.visibility)
                .unwrap_or(CloudStudyVisibility::Private),
            installed_version: summary.latest_version.max(1),
            latest_known_version: None,
            latest_changelog: (!summary.latest_changelog.is_empty())
                .then(|| summary.latest_changelog.clone()),
            description: (!summary.description.is_empty()).then(|| summary.description.clone()),
        });
        self.save_project(&project)?;
        Ok(project)
    }

    /// Saves a cloud script bundle under `target_identifier` (defaulting to
    /// `community.<script_id>`), preserving favorites and updating cloud metadata. With a
    /// locally compiled `artifact` it installs or upgrades the runnable study; without one it
    /// keeps only the source for editing.
    pub(crate) fn save_cloud_bundle(
        &self,
        target_identifier: Option<&str>,
        bundle: &aeris_account_runtime::CloudScriptBundle,
        artifact: Option<&CompiledStudyArtifact>,
    ) -> Result<StudyProject, String> {
        let identifier = target_identifier.map_or_else(
            || community_study_identifier(&bundle.script_id),
            str::to_owned,
        );
        let dir = self.project_dir(&identifier)?;
        let existing = dir
            .join(MANIFEST_FILE_NAME)
            .exists()
            .then(|| load_one_project(&dir).ok())
            .flatten();

        let mut capabilities: BTreeSet<StudyProjectCapability> = bundle
            .capabilities
            .iter()
            .filter_map(|raw| capability_from_str(raw))
            .collect();
        if capabilities.is_empty() {
            capabilities.insert(StudyProjectCapability::MarketBars);
        }
        let parsed = parse_study_source_spec(&bundle.source, &bundle.name);
        let implementation_revision = existing.as_ref().map_or(bundle.version.max(1), |prev| {
            prev.manifest
                .implementation_revision
                .saturating_add(1)
                .max(bundle.version)
        });

        let manifest = StudyProjectManifest {
            manifest_version: aeris_study_sdk::project::STUDY_PROJECT_MANIFEST_VERSION,
            identifier: identifier.clone(),
            name: bundle.name.clone(),
            short_title: bundle.short_title.clone().or(parsed.short_title),
            script_version: parsed.script_version,
            kind: StudyScriptKind::from_str_id(&bundle.kind).unwrap_or(parsed.kind),
            favorite: existing.as_ref().is_some_and(|prev| prev.manifest.favorite),
            sdk_compatibility_epoch: aeris_study_sdk::STUDY_SDK_COMPATIBILITY_EPOCH,
            implementation_revision,
            capabilities,
            last_good_source_sha256: artifact.map(|a| a.source_sha256.clone()),
            last_good_artifact_sha256: artifact.map(|a| a.artifact_sha256.clone()),
            cloud: Some(CloudStudyOrigin {
                cloud_id: bundle.script_id.clone(),
                publisher_id: bundle.publisher_id.clone(),
                publisher_name: bundle.publisher_name.clone(),
                official: bundle.official,
                visibility: CloudStudyVisibility::from_str_id(&bundle.visibility)
                    .unwrap_or(CloudStudyVisibility::Public),
                installed_version: bundle.version.max(1),
                latest_known_version: None,
                latest_changelog: (!bundle.changelog.is_empty()).then(|| bundle.changelog.clone()),
                description: (!bundle.description.is_empty()).then(|| bundle.description.clone()),
            }),
        };

        let project = StudyProject {
            manifest,
            source: bundle.source.clone(),
            last_good_source: Some(bundle.source.clone()),
            diagnostics: Vec::new(),
        };
        self.save_project(&project)?;
        if let Some(artifact) = artifact {
            self.save_last_good_wasm(
                &identifier,
                &artifact.source_sha256,
                &artifact.toolchain_identity,
                &artifact.wasm_bytes,
            )?;
        }
        Ok(project)
    }

    /// Collects all installed cloud-linked scripts for one batched update check.
    #[must_use]
    pub(crate) fn list_installed_cloud_versions(
        &self,
    ) -> Vec<(String, aeris_account_runtime::CheckUpdatesItem)> {
        self.list_menu_scripts()
            .into_iter()
            .filter_map(|manifest| {
                let cloud = manifest.cloud?;
                Some((
                    manifest.identifier,
                    aeris_account_runtime::CheckUpdatesItem {
                        script_id: cloud.cloud_id,
                        installed_version: cloud.installed_version,
                    },
                ))
            })
            .collect()
    }

    /// Persists server-reported newer versions onto matching installed manifests and returns
    /// `(local_identifier, updated_origin)` pairs for active charts to refresh their legend badge.
    pub(crate) fn record_available_updates(
        &self,
        updates: &[aeris_account_runtime::CloudScriptUpdate],
    ) -> Vec<(String, CloudStudyOrigin)> {
        if updates.is_empty() {
            return Vec::new();
        }
        let by_cloud_id: std::collections::HashMap<
            &str,
            &aeris_account_runtime::CloudScriptUpdate,
        > = updates.iter().map(|u| (u.script_id.as_str(), u)).collect();
        let mut notified = Vec::new();
        for manifest in self.list_menu_scripts() {
            let Some(cloud) = manifest.cloud.as_ref() else {
                continue;
            };
            let Some(update) = by_cloud_id.get(cloud.cloud_id.as_str()) else {
                continue;
            };
            if update.latest_version <= cloud.installed_version {
                continue;
            }
            if let Ok(dir) = self.project_dir(&manifest.identifier)
                && let Ok(mut project) = load_one_project(&dir)
                && let Some(origin) = project.manifest.cloud.as_mut()
            {
                origin.latest_known_version = Some(update.latest_version);
                origin.latest_changelog =
                    (!update.latest_changelog.is_empty()).then(|| update.latest_changelog.clone());
                origin.publisher_name.clone_from(&update.publisher_name);
                origin.official = update.official;
                let updated_origin = origin.clone();
                if self.save_project(&project).is_ok() {
                    notified.push((manifest.identifier, updated_origin));
                }
            }
        }
        notified
    }

    /// Saves a bounded local version-history snapshot of `source` under `<project>/history/`.
    /// Retains at most [`MAXIMUM_HISTORY_SNAPSHOTS`] newest snapshots per project.
    pub(crate) fn save_history_snapshot(
        &self,
        identifier: &str,
        source: &str,
    ) -> Result<String, String> {
        validate_study_source(source).map_err(|err| format!("invalid snapshot source: {err:?}"))?;
        let hist_dir = self.project_dir(identifier)?.join(HISTORY_DIR_NAME);
        fs::create_dir_all(&hist_dir).map_err(|err| format!("create history dir failed: {err}"))?;
        let seq = BUILD_DIR_NONCE.fetch_add(1, Ordering::Relaxed);
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let name = format!("snap_{ts:012}_{seq:06}.rs");
        atomic_write(&hist_dir.join(&name), source.as_bytes())
            .map_err(|err| format!("write history snapshot failed: {err}"))?;

        if let Ok(entries) = fs::read_dir(&hist_dir) {
            let mut files: Vec<PathBuf> = entries
                .filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| p.is_file())
                .collect();
            files.sort();
            while files.len() > MAXIMUM_HISTORY_SNAPSHOTS {
                if let Some(oldest) = files.first().cloned() {
                    let _ = fs::remove_file(oldest).ok();
                    files.remove(0);
                }
            }
        }
        Ok(name)
    }

    /// Lists saved snapshot filenames for `identifier` from newest to oldest.
    #[must_use]
    pub(crate) fn list_history_snapshots(&self, identifier: &str) -> Vec<String> {
        let Ok(dir) = self.project_dir(identifier) else {
            return Vec::new();
        };
        let Ok(entries) = fs::read_dir(dir.join(HISTORY_DIR_NAME)) else {
            return Vec::new();
        };
        let mut names: Vec<String> = entries
            .filter_map(Result::ok)
            .filter(|e| e.path().is_file())
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        names.sort();
        names.reverse();
        names
    }

    /// Loads one saved version-history snapshot by filename.
    pub(crate) fn load_history_snapshot(
        &self,
        identifier: &str,
        snapshot_name: &str,
    ) -> Result<String, String> {
        if snapshot_name.contains('/')
            || snapshot_name.contains('\\')
            || snapshot_name.contains("..")
        {
            return Err("invalid snapshot filename".to_string());
        }
        let path = self
            .project_dir(identifier)?
            .join(HISTORY_DIR_NAME)
            .join(snapshot_name);
        fs::read_to_string(path).map_err(|err| format!("read snapshot failed: {err}"))
    }

    /// Reads the current editable `lib.rs` of another study project for `// @use: <id>` imports.
    pub(crate) fn load_project_source(&self, identifier: &str) -> Result<String, String> {
        let path = self.project_dir(identifier)?.join(SOURCE_FILE_NAME);
        fs::read_to_string(path).map_err(|err| format!("library `{identifier}` not found: {err}"))
    }

    /// Deletes one persisted study project directory.
    ///
    /// # Errors
    /// Returns an error if the identifier is invalid or removal fails.
    pub(crate) fn delete_project(&self, identifier: &str) -> Result<(), String> {
        let dir = self.project_dir(identifier)?;
        if dir.exists() {
            fs::remove_dir_all(&dir)
                .map_err(|error| format!("delete project dir failed: {error}"))?;
        }
        Ok(())
    }

    /// Prunes stale or incompatible cached artifact receipts under `.artifact_cache/` while
    /// keeping user project source files untouched.
    pub(crate) fn prune_stale_artifact_cache(&self, host_toolchain_identity: &str) -> usize {
        let cache_dir = self.root.join(ARTIFACT_CACHE_DIR_NAME);
        let Ok(entries) = fs::read_dir(&cache_dir) else {
            return 0;
        };
        let mut kept: Vec<PathBuf> = Vec::new();
        let mut removed = 0;
        for entry in entries.filter_map(Result::ok) {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let compatible = fs::read_to_string(&path)
                .ok()
                .and_then(|raw| serde_json::from_str::<StoredCacheKey>(&raw).ok())
                .is_some_and(|stored| {
                    StudyArtifactCacheKey {
                        policy_version: stored.policy_version,
                        sdk_compatibility_epoch: stored.sdk_compatibility_epoch,
                        sandbox_abi_version: stored.sandbox_abi_version,
                        toolchain_identity: stored.toolchain_identity,
                        target_triple: stored.target_triple,
                        source_sha256: stored.source_sha256,
                        lockfile_sha256: stored.lockfile_sha256,
                    }
                    .is_compatible_with_host(host_toolchain_identity)
                });
            if compatible {
                kept.push(path);
            } else if fs::remove_file(&path).is_ok() {
                removed += 1;
            }
        }
        kept.sort();
        if kept.len() > MAXIMUM_RETAINED_ARTIFACT_CACHE_ENTRIES {
            let excess = kept.len() - MAXIMUM_RETAINED_ARTIFACT_CACHE_ENTRIES;
            for path in kept.into_iter().take(excess) {
                if fs::remove_file(&path).is_ok() {
                    removed += 1;
                }
            }
        }
        removed
    }

    fn project_dir(&self, identifier: &str) -> Result<PathBuf, String> {
        if identifier.is_empty()
            || identifier.contains('/')
            || identifier.contains('\\')
            || identifier.contains("..")
        {
            return Err("invalid study project identifier path".to_string());
        }
        Ok(self.root.join(identifier))
    }
}

fn load_one_manifest(dir: &Path) -> Result<StudyProjectManifest, String> {
    let manifest_raw = fs::read_to_string(dir.join(MANIFEST_FILE_NAME))
        .map_err(|error| format!("read manifest in {}: {error}", dir.display()))?;
    let stored: StoredManifest = serde_json::from_str(&manifest_raw)
        .map_err(|error| format!("parse manifest in {}: {error}", dir.display()))?;
    let manifest = StudyProjectManifest::try_from(stored)?;
    if !dir.join(SOURCE_FILE_NAME).is_file() {
        return Err(format!("missing source in {}", dir.display()));
    }
    Ok(manifest)
}

fn load_one_project(dir: &Path) -> Result<StudyProject, String> {
    let manifest = load_one_manifest(dir)?;

    let source_path = dir.join(SOURCE_FILE_NAME);
    let metadata = fs::metadata(&source_path)
        .map_err(|error| format!("stat source in {}: {error}", dir.display()))?;
    if usize::try_from(metadata.len()).unwrap_or(usize::MAX) > MAXIMUM_STUDY_SOURCE_BYTES {
        return Err(format!("source in {} exceeds size bound", dir.display()));
    }
    let source = fs::read_to_string(&source_path)
        .map_err(|error| format!("read source in {}: {error}", dir.display()))?;
    validate_study_source(&source)
        .map_err(|error| format!("invalid source in {}: {error:?}", dir.display()))?;

    let last_good_path = dir.join(LAST_GOOD_FILE_NAME);
    let last_good_source = if last_good_path.exists() {
        let content = fs::read_to_string(&last_good_path)
            .map_err(|error| format!("read last_good in {}: {error}", dir.display()))?;
        validate_study_source(&content).ok().map(|()| content)
    } else {
        None
    };

    Ok(StudyProject {
        manifest,
        source,
        last_good_source,
        diagnostics: Vec::new(),
    })
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    aeris_platform_runtime::fs::write_file_durably(path, bytes)
        .map_err(|error| format!("durable write {} failed: {error}", path.display()))
}

const STUDY_PROJECT_BUNDLE_VERSION: u32 = 1;

#[derive(Clone, Debug, Deserialize, Serialize)]
struct StoredCacheKey {
    policy_version: u32,
    sdk_compatibility_epoch: u32,
    sandbox_abi_version: u32,
    toolchain_identity: String,
    target_triple: String,
    source_sha256: String,
    lockfile_sha256: String,
}

/// Probes whether a local Rust compiler and `wasm32-unknown-unknown` sandbox target are available.
/// Caches the detected status in-process to avoid spawning repeated `rustc` checks.
#[must_use]
pub(crate) fn probe_study_dev_pack() -> StudyDevPackStatus {
    if let Ok(guard) = DEV_PACK_CACHE.lock()
        && let Some(cached) = guard.as_ref()
    {
        return cached.clone();
    }
    probe_study_dev_pack_fresh()
}

/// Forces a fresh probe of the local Rust compiler and `wasm32-unknown-unknown` target,
/// updating the in-process cache.
#[must_use]
pub(crate) fn probe_study_dev_pack_fresh() -> StudyDevPackStatus {
    let status = probe_study_dev_pack_uncached();
    if let Ok(mut guard) = DEV_PACK_CACHE.lock() {
        *guard = Some(status.clone());
    }
    status
}

fn parse_rustc_semver(version_line: &str) -> Option<(u32, u32, u32)> {
    let token = version_line
        .split_whitespace()
        .find(|part| part.bytes().next().is_some_and(|b| b.is_ascii_digit()))?;
    let core = token.split('-').next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next()?.parse::<u32>().ok()?;
    let patch = parts
        .next()
        .and_then(|p| p.parse::<u32>().ok())
        .unwrap_or(0);
    Some((major, minor, patch))
}

fn rustc_supports_edition_2024(version_line: &str) -> bool {
    parse_rustc_semver(version_line)
        .is_some_and(|(major, minor, _)| (major, minor) >= RUSTC_MINIMUM_VERSION)
}

fn resolve_rustc_binary_for_edition_2024() -> Option<(PathBuf, String)> {
    let primary = resolve_toolchain_binary("rustc");
    if let Ok(output) = hidden_command(&primary).arg("--version").output()
        && output.status.success()
    {
        let ver = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if rustc_supports_edition_2024(&ver) {
            return Some((primary, ver));
        }
    }
    let rustup = resolve_toolchain_binary("rustup");
    if let Ok(which_out) = hidden_command(&rustup)
        .args(["which", "--toolchain", "stable", "rustc"])
        .output()
        && which_out.status.success()
    {
        let path_str = String::from_utf8_lossy(&which_out.stdout)
            .trim()
            .to_string();
        if !path_str.is_empty() {
            let candidate = PathBuf::from(path_str);
            if let Ok(ver_out) = hidden_command(&candidate).arg("--version").output()
                && ver_out.status.success()
            {
                let ver = String::from_utf8_lossy(&ver_out.stdout).trim().to_string();
                if rustc_supports_edition_2024(&ver) {
                    return Some((candidate, ver));
                }
            }
        }
    }
    None
}

fn probe_study_dev_pack_uncached() -> StudyDevPackStatus {
    let Some((rustc, rustc_version)) = resolve_rustc_binary_for_edition_2024() else {
        return StudyDevPackStatus::Unavailable;
    };
    let target_ok = hidden_command(&rustc)
        .args([
            "--print",
            "target-libdir",
            "--target",
            STUDY_SANDBOX_TARGET_TRIPLE,
        ])
        .output()
        .is_ok_and(|out| {
            out.status.success() && {
                let libdir = String::from_utf8_lossy(&out.stdout);
                let trimmed = libdir.trim();
                !trimmed.is_empty() && Path::new(trimmed).exists()
            }
        });
    if target_ok {
        StudyDevPackStatus::Ready {
            rustc_version,
            target_triple: STUDY_SANDBOX_TARGET_TRIPLE.to_string(),
        }
    } else {
        StudyDevPackStatus::MissingSandboxTarget {
            rustc_version,
            required_target: STUDY_SANDBOX_TARGET_TRIPLE.to_string(),
        }
    }
}

/// Attempts to install the pinned zero-authority WebAssembly sandbox target via `rustup`
/// and re-probes the local Development Pack status.
pub(crate) fn install_wasm_sandbox_target() -> Result<StudyDevPackStatus, String> {
    let rustup = resolve_toolchain_binary("rustup");
    let output = hidden_command(&rustup)
        .args(["target", "add", STUDY_SANDBOX_TARGET_TRIPLE])
        .output()
        .map_err(|err| format!("failed to run rustup: {err}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "rustup target add {STUDY_SANDBOX_TARGET_TRIPLE} failed: {}",
            stderr.trim()
        ));
    }
    Ok(probe_study_dev_pack_fresh())
}

/// Installs the minimal local Rust + `wasm32-unknown-unknown` Development Pack via the official
/// `rustup` bootstrapper (`--profile minimal`, skipping docs/clippy/rustfmt for fastest setup and
/// requiring no Visual Studio C++ Build Tools on Windows because WASM links via bundled `rust-lld`).
#[allow(clippy::too_many_lines)]
pub(crate) fn install_rust_dev_pack() -> Result<StudyDevPackStatus, String> {
    let rustup = resolve_toolchain_binary("rustup");
    if hidden_command(&rustup)
        .arg("--version")
        .output()
        .is_ok_and(|out| out.status.success())
    {
        let out = hidden_command(&rustup)
            .args([
                "toolchain",
                "install",
                "stable",
                "--profile",
                "minimal",
                "--target",
                STUDY_SANDBOX_TARGET_TRIPLE,
            ])
            .output()
            .map_err(|err| format!("failed to run rustup: {err}"))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            return Err(format!(
                "rustup toolchain install failed: {}",
                stderr.trim()
            ));
        }
        // Keep the user's global `rustup default` toolchain untouched; `resolve_rustc_binary_for_edition_2024`
        // automatically probes `rustup which --toolchain stable rustc` when needed.
        let status = probe_study_dev_pack_fresh();
        return match status {
            StudyDevPackStatus::Ready { .. } => Ok(status),
            _ => install_wasm_sandbox_target(),
        };
    }

    #[cfg(windows)]
    {
        let nonce = BUILD_DIR_NONCE.fetch_add(1, Ordering::Relaxed);
        let init_exe = std::env::temp_dir().join(format!(
            "aeris_rustup_init_{}_{nonce}.exe",
            std::process::id()
        ));
        let dl = hidden_command("curl.exe")
            .args([
                "-fsSL",
                "--retry",
                "2",
                "-o",
                &init_exe.to_string_lossy(),
                "https://win.rustup.rs/x86_64",
            ])
            .output()
            .map_err(|err| format!("failed to download rustup-init.exe: {err}"))?;
        if !dl.status.success() || !init_exe.is_file() {
            let _ = fs::remove_file(&init_exe).ok();
            let stderr = String::from_utf8_lossy(&dl.stderr);
            return Err(format!(
                "failed to download official rustup installer: {}",
                stderr.trim()
            ));
        }
        let install = hidden_command(&init_exe)
            .args([
                "-y",
                "--profile",
                "minimal",
                "--default-toolchain",
                "stable",
                "--target",
                STUDY_SANDBOX_TARGET_TRIPLE,
            ])
            .output();
        let _ = fs::remove_file(&init_exe).ok();
        let install = install.map_err(|err| format!("failed to launch rustup-init.exe: {err}"))?;
        if !install.status.success() {
            let stderr = String::from_utf8_lossy(&install.stderr);
            return Err(format!(
                "rustup minimal installation failed: {}",
                stderr.trim()
            ));
        }
    }

    #[cfg(not(windows))]
    {
        let script = format!(
            "curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain stable --target {STUDY_SANDBOX_TARGET_TRIPLE}"
        );
        let install = hidden_command("sh")
            .args(["-c", &script])
            .output()
            .map_err(|err| format!("failed to launch rustup bootstrapper: {err}"))?;
        if !install.status.success() {
            let stderr = String::from_utf8_lossy(&install.stderr);
            return Err(format!(
                "rustup minimal installation failed: {}",
                stderr.trim()
            ));
        }
    }

    let status = probe_study_dev_pack_fresh();
    if matches!(status, StudyDevPackStatus::Ready { .. }) {
        Ok(status)
    } else {
        Err("Rust installer completed, but `rustc` with `wasm32-unknown-unknown` was not detected yet. Try Re-check Rust toolchain.".to_string())
    }
}

/// Validated output of one controlled Rust -> WebAssembly study compilation.
#[derive(Clone, Debug)]
pub(crate) struct CompiledStudyArtifact {
    pub(crate) wasm_bytes: Vec<u8>,
    pub(crate) artifact_sha256: String,
    pub(crate) source_sha256: String,
    pub(crate) toolchain_identity: String,
    pub(crate) compiled: CompiledWasmStudy,
}

const WASM_HOST_API_PRELUDE: &str = include_str!("wasm_guest_harness/prelude.txt");

const WASM_RUN_ENTRYPOINT: &str = include_str!("wasm_guest_harness/run_entrypoint.txt");
const WASM_MULTI_ENTRYPOINT: &str = include_str!("wasm_guest_harness/multi_entrypoint.txt");
const WASM_INCREMENTAL_ENTRYPOINT: &str =
    include_str!("wasm_guest_harness/incremental_entrypoint.txt");
const WASM_SINGLE_ENTRYPOINT: &str = include_str!("wasm_guest_harness/single_entrypoint.txt");

fn source_uses_run_entrypoint(source: &str) -> bool {
    source.lines().any(|line| {
        let code = line.split("//").next().unwrap_or("");
        code.contains("fn run(")
    })
}

fn source_uses_multi_output_entrypoint(source: &str) -> bool {
    source.lines().any(|line| {
        let code = line.split("//").next().unwrap_or("");
        code.contains("fn calculate_multi")
    })
}

fn source_uses_incremental_entrypoint(source: &str) -> bool {
    source.lines().any(|line| {
        let code = line.split("//").next().unwrap_or("");
        code.contains("fn on_bar")
    })
}

#[derive(Deserialize)]
struct RustcJsonDiagnostic {
    #[serde(default)]
    level: String,
    #[serde(default)]
    message: String,
    #[serde(default)]
    code: Option<RustcJsonCode>,
    #[serde(default)]
    spans: Vec<RustcJsonSpan>,
}

#[derive(Deserialize)]
struct RustcJsonCode {
    code: String,
}

#[derive(Deserialize)]
struct RustcJsonSpan {
    #[serde(default)]
    file_name: String,
    #[serde(default)]
    line_start: u32,
    #[serde(default)]
    column_start: u32,
    #[serde(default)]
    is_primary: bool,
}

fn parse_rustc_json_diagnostics(stderr: &str) -> Vec<StudyDiagnostic> {
    let mut out = Vec::new();
    for line in stderr.lines() {
        if out.len() >= MAXIMUM_STUDY_DIAGNOSTICS {
            break;
        }
        let Ok(diag) = serde_json::from_str::<RustcJsonDiagnostic>(line) else {
            continue;
        };
        let severity = match diag.level.as_str() {
            "error" | "error: internal compiler error" => StudyDiagnosticSeverity::Error,
            "warning" => StudyDiagnosticSeverity::Warning,
            _ => continue,
        };
        let primary = diag
            .spans
            .iter()
            .find(|span| span.is_primary && span.file_name.ends_with("user_study.rs"))
            .or_else(|| diag.spans.iter().find(|span| span.is_primary))
            .or_else(|| diag.spans.first());
        let (line_no, col_no) = primary.map_or((1, 1), |span| {
            (span.line_start.max(1), span.column_start.max(1))
        });
        out.push(StudyDiagnostic {
            severity,
            line: line_no,
            column: col_no,
            code: diag.code.map(|c| c.code),
            message: diag.message,
        });
    }
    if out.is_empty() && !stderr.trim().is_empty() {
        out.push(StudyDiagnostic {
            severity: StudyDiagnosticSeverity::Error,
            line: 1,
            column: 1,
            code: Some("AERIS_RUSTC_ERROR".to_string()),
            message: stderr.lines().take(3).collect::<Vec<_>>().join(" | "),
        });
    }
    out
}

/// Parses up to [`MAXIMUM_LIBRARY_IMPORTS`] `// @use: <project_id>` library import directives.
#[must_use]
pub(crate) fn parse_library_imports(source: &str) -> Vec<String> {
    let mut libs = Vec::new();
    for raw_line in source.lines().take(80) {
        let Some(comment) = raw_line.trim().strip_prefix("//") else {
            continue;
        };
        let content = comment.trim();
        if let Some(id) = content
            .get(..5)
            .filter(|prefix| prefix.eq_ignore_ascii_case("@use:"))
            .map(|_| content[5..].trim())
            && !id.is_empty()
            && !libs.iter().any(|existing| existing == id)
        {
            libs.push(id.to_string());
            if libs.len() >= MAXIMUM_LIBRARY_IMPORTS {
                break;
            }
        }
    }
    libs
}

fn sanitize_library_module_name(identifier: &str) -> String {
    let raw = identifier.rsplit('.').next().unwrap_or(identifier);
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push('_');
        }
    }
    if out.is_empty() || out.as_bytes()[0].is_ascii_digit() {
        out.insert_str(0, "lib_");
    }
    out
}

/// Formats Rust study source using `rustfmt` when available, falling back to deterministic
/// indentation & blank-line normalization when `rustfmt` is not installed.
#[must_use]
pub(crate) fn format_study_source(source: &str) -> String {
    use std::io::Write;
    use std::process::Stdio;
    if let Ok(mut child) = hidden_command(resolve_toolchain_binary("rustfmt"))
        .args([
            "--edition",
            "2024",
            "--config",
            "max_width=100,tab_spaces=4",
            "--emit",
            "stdout",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        if let Some(mut stdin) = child.stdin.take() {
            drop(stdin.write_all(source.as_bytes()));
        }
        if let Ok(out) = child.wait_with_output()
            && out.status.success()
            && let Ok(formatted) = String::from_utf8(out.stdout)
            && !formatted.trim().is_empty()
        {
            return formatted;
        }
    }
    let mut depth: usize = 0;
    let mut out = String::with_capacity(source.len());
    let mut prev_blank = false;
    for raw in source.lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            if !prev_blank && !out.is_empty() {
                out.push('\n');
            }
            prev_blank = true;
            continue;
        }
        prev_blank = false;
        let leading_closes = trimmed
            .bytes()
            .take_while(|b| matches!(b, b'}' | b')' | b']'))
            .count();
        if leading_closes > 0 {
            depth = depth.saturating_sub(leading_closes);
        }
        for _ in 0..depth {
            out.push_str("    ");
        }
        out.push_str(trimmed);
        out.push('\n');
        let code = trimmed.split("//").next().unwrap_or("");
        let mut opens = 0usize;
        let mut closes = 0usize;
        let mut in_str = false;
        let mut escaped = false;
        for b in code.bytes() {
            if escaped {
                escaped = false;
                continue;
            }
            match b {
                b'\\' if in_str => escaped = true,
                b'"' => in_str = !in_str,
                b'{' if !in_str => opens += 1,
                b'}' if !in_str => closes += 1,
                _ => {}
            }
        }
        let trailing_closes =
            closes.saturating_sub(trimmed.bytes().take_while(|b| *b == b'}').count());
        depth = depth.saturating_add(opens).saturating_sub(trailing_closes);
    }
    out
}

/// Compiles user-authored Rust study source into a zero-authority WebAssembly module
/// (`wasm32-unknown-unknown`) using a controlled Aeris-owned ABI v1 harness, and validates
/// the resulting `.wasm` bytes inside `wasmi`.
///
/// # Errors
/// Returns bounded structured [`StudyDiagnostic`]s on static policy failure, missing dev pack,
/// `rustc` compilation error, or `wasmi` zero-authority / ABI validation failure.
pub(crate) fn compile_study_source_to_wasm(
    source: &str,
) -> Result<CompiledStudyArtifact, Vec<StudyDiagnostic>> {
    compile_study_source_to_wasm_with_store(source, None)
}

/// Compiles user-authored Rust study source into a zero-authority WebAssembly module, resolving
/// any `// @use: <lib_id>` library imports from `store`.
pub(crate) fn compile_study_source_to_wasm_with_store(
    source: &str,
    store: Option<&StudyProjectStore>,
) -> Result<CompiledStudyArtifact, Vec<StudyDiagnostic>> {
    compile_study_source_to_wasm_impl(source, store, false)
}

/// Interactive UI build entry point that supersedes and kills any prior in-flight UI `rustc`
/// process before compiling.
pub(crate) fn compile_study_source_to_wasm_superseding(
    source: &str,
    store: Option<&StudyProjectStore>,
) -> Result<CompiledStudyArtifact, Vec<StudyDiagnostic>> {
    compile_study_source_to_wasm_impl(source, store, true)
}

#[allow(clippy::too_many_lines)]
fn compile_study_source_to_wasm_impl(
    source: &str,
    store: Option<&StudyProjectStore>,
    supersede_active_ui_build: bool,
) -> Result<CompiledStudyArtifact, Vec<StudyDiagnostic>> {
    let static_diags = validate_study_source_static(source);
    if !static_diags.is_empty() {
        return Err(static_diags);
    }

    let toolchain_identity = match probe_study_dev_pack() {
        StudyDevPackStatus::Ready { rustc_version, .. } => rustc_version,
        StudyDevPackStatus::MissingSandboxTarget {
            required_target, ..
        } => {
            return Err(vec![StudyDiagnostic {
                severity: StudyDiagnosticSeverity::Error,
                line: 1,
                column: 1,
                code: Some("AERIS_DEV_PACK_TARGET".to_string()),
                message: format!(
                    "Missing WebAssembly target `{required_target}`. Install with: rustup target add {required_target}"
                ),
            }]);
        }
        StudyDevPackStatus::Unavailable => {
            return Err(vec![StudyDiagnostic {
                severity: StudyDiagnosticSeverity::Error,
                line: 1,
                column: 1,
                code: Some("AERIS_DEV_PACK_MISSING".to_string()),
                message: format!(
                    "Rust compiler (`rustc` >= {}.{}) not found. Install Rust 1.85+ and `{STUDY_SANDBOX_TARGET_TRIPLE}` to build user studies.",
                    RUSTC_MINIMUM_VERSION.0, RUSTC_MINIMUM_VERSION.1
                ),
            }]);
        }
    };

    let mut lib_sources: Vec<(String, String, String)> = Vec::new();
    let mut lib_decls = String::new();
    for lib_id in parse_library_imports(source) {
        let Some(project_store) = store else {
            return Err(vec![StudyDiagnostic {
                severity: StudyDiagnosticSeverity::Error,
                line: 1,
                column: 1,
                code: Some("AERIS_LIB_UNAVAILABLE".to_string()),
                message: format!(
                    "library import `@use: {lib_id}` requires an active project store"
                ),
            }]);
        };
        let lib_src = match project_store.load_project_source(&lib_id) {
            Ok(s) => s,
            Err(err) => {
                return Err(vec![StudyDiagnostic {
                    severity: StudyDiagnosticSeverity::Error,
                    line: 1,
                    column: 1,
                    code: Some("AERIS_LIB_NOT_FOUND".to_string()),
                    message: err,
                }]);
            }
        };
        let lib_diags = validate_study_source_static(&lib_src);
        if !lib_diags.is_empty() {
            return Err(lib_diags);
        }
        let mod_name = sanitize_library_module_name(&lib_id);
        let _ = std::fmt::Write::write_fmt(
            &mut lib_decls,
            format_args!("#[forbid(unsafe_code)]\n#[allow(unused)]\npub mod {mod_name};\n"),
        )
        .ok();
        lib_sources.push((lib_id, mod_name, lib_src));
    }

    let harness_src = if source_uses_run_entrypoint(source) {
        format!("{lib_decls}{WASM_HOST_API_PRELUDE}{WASM_RUN_ENTRYPOINT}")
    } else if source_uses_incremental_entrypoint(source) {
        format!("{lib_decls}{WASM_HOST_API_PRELUDE}{WASM_INCREMENTAL_ENTRYPOINT}")
    } else if source_uses_multi_output_entrypoint(source) {
        format!("{lib_decls}{WASM_HOST_API_PRELUDE}{WASM_MULTI_ENTRYPOINT}")
    } else {
        format!("{lib_decls}{WASM_HOST_API_PRELUDE}{WASM_SINGLE_ENTRYPOINT}")
    };

    // Content-addressed cache key covering toolchain, harness/prelude, libraries, and user source.
    let mut cache_hasher = Sha256::new();
    cache_hasher.update(harness_src.as_bytes());
    cache_hasher.update(b"\0");
    for (lib_id, _, lib_src) in &lib_sources {
        cache_hasher.update(lib_id.as_bytes());
        cache_hasher.update(b"=");
        cache_hasher.update(lib_src.as_bytes());
        cache_hasher.update(b"\0");
    }
    cache_hasher.update(source.as_bytes());
    let mut effective_input_sha = String::with_capacity(64);
    for byte in cache_hasher.finalize() {
        use std::fmt::Write;
        let _ = write!(&mut effective_input_sha, "{byte:02x}").ok();
    }
    let user_source_sha = source_sha256_hex(source);
    let cache_key = StudyArtifactCacheKey::for_host(
        &toolchain_identity,
        &effective_input_sha,
        &effective_input_sha,
    );
    if let Some(project_store) = store {
        let cache_dir = project_store.root.join(ARTIFACT_CACHE_DIR_NAME);
        let slug = cache_key.cache_slug();
        let receipt_path = cache_dir.join(format!("{slug}.json"));
        let cached_wasm_path = cache_dir.join(format!("{slug}.wasm"));
        if let (Ok(receipt_raw), Ok(wasm_bytes)) = (
            fs::read_to_string(&receipt_path),
            fs::read(&cached_wasm_path),
        ) && let Ok(stored) = serde_json::from_str::<StoredCacheKey>(&receipt_raw)
            && stored.source_sha256 == effective_input_sha
            && stored.toolchain_identity == toolchain_identity
            && (StudyArtifactCacheKey {
                policy_version: stored.policy_version,
                sdk_compatibility_epoch: stored.sdk_compatibility_epoch,
                sandbox_abi_version: stored.sandbox_abi_version,
                toolchain_identity: stored.toolchain_identity,
                target_triple: stored.target_triple,
                source_sha256: stored.source_sha256,
                lockfile_sha256: stored.lockfile_sha256,
            })
            .is_compatible_with_host(&toolchain_identity)
            && let Ok(compiled) =
                CompiledWasmStudy::from_bytes(&wasm_bytes, StudySandboxLimits::default())
        {
            return Ok(CompiledStudyArtifact {
                artifact_sha256: bytes_sha256_hex(&wasm_bytes),
                source_sha256: user_source_sha,
                toolchain_identity,
                wasm_bytes,
                compiled,
            });
        }
    }

    let nonce = BUILD_DIR_NONCE.fetch_add(1, Ordering::Relaxed);
    let build_dir =
        std::env::temp_dir().join(format!("aeris_study_wasm_{}_{nonce}", std::process::id()));
    let cleanup = |dir: &Path| {
        let _ = fs::remove_dir_all(dir).ok();
    };
    if let Err(err) = fs::create_dir_all(&build_dir) {
        return Err(vec![StudyDiagnostic {
            severity: StudyDiagnosticSeverity::Error,
            line: 1,
            column: 1,
            code: Some("AERIS_BUILD_IO".to_string()),
            message: format!("failed to create temporary build directory: {err}"),
        }]);
    }

    let harness_path = build_dir.join("harness.rs");
    let user_path = build_dir.join("user_study.rs");
    let out_wasm_path = build_dir.join("study.wasm");

    let write_scratch = |path: &Path, bytes: &[u8]| -> std::io::Result<()> {
        use std::io::Write;
        fs::File::create(path)?.write_all(bytes)
    };

    for (lib_id, mod_name, lib_src) in &lib_sources {
        let lib_file = build_dir.join(format!("{mod_name}.rs"));
        if let Err(err) = write_scratch(&lib_file, lib_src.as_bytes()) {
            cleanup(&build_dir);
            return Err(vec![StudyDiagnostic {
                severity: StudyDiagnosticSeverity::Error,
                line: 1,
                column: 1,
                code: Some("AERIS_BUILD_IO".to_string()),
                message: format!("failed to stage library `{lib_id}`: {err}"),
            }]);
        }
    }

    if let Err(err) = write_scratch(&harness_path, harness_src.as_bytes())
        .and_then(|()| write_scratch(&user_path, source.as_bytes()))
    {
        cleanup(&build_dir);
        return Err(vec![StudyDiagnostic {
            severity: StudyDiagnosticSeverity::Error,
            line: 1,
            column: 1,
            code: Some("AERIS_BUILD_IO".to_string()),
            message: format!("failed to stage study source for compilation: {err}"),
        }]);
    }

    // Supersede-cancel any prior in-flight `rustc` process before spawning the new build.
    let cancel_flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let rustc = resolve_rustc_binary_for_edition_2024()
        .map_or_else(|| resolve_toolchain_binary("rustc"), |(p, _)| p);
    let mut cmd = hidden_command(&rustc);
    cmd.args([
        "--edition",
        "2024",
        "--crate-type",
        "cdylib",
        "--target",
        STUDY_SANDBOX_TARGET_TRIPLE,
        "-O",
        "-C",
        "panic=abort",
        "-C",
        "strip=symbols",
        "--error-format=json",
    ])
    .arg("-o")
    .arg(&out_wasm_path)
    .arg(&harness_path)
    .stdout(std::process::Stdio::null())
    .stderr(std::process::Stdio::piped());

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(err) => {
            cleanup(&build_dir);
            return Err(vec![StudyDiagnostic {
                severity: StudyDiagnosticSeverity::Error,
                line: 1,
                column: 1,
                code: Some("AERIS_RUSTC_SPAWN".to_string()),
                message: format!("failed to invoke rustc: {err}"),
            }]);
        }
    };
    let child_pid = child.id();
    let prior_pid = if supersede_active_ui_build {
        ACTIVE_BUILD_SLOT.lock().ok().and_then(|mut guard| {
            let prev = guard.as_ref().and_then(|active| {
                active.cancelled.store(true, Ordering::Release);
                active.child_pid
            });
            *guard = Some(ActiveRustcProcess {
                build_id: nonce,
                cancelled: std::sync::Arc::clone(&cancel_flag),
                child_pid: Some(child_pid),
            });
            prev
        })
    } else {
        None
    };
    if let Some(pid) = prior_pid {
        kill_pid_if_running(pid);
    }

    // Read stderr on a helper thread while polling child exit against timeout/cancellation so
    // pipe buffers never deadlock and superseded or stalled builds terminate promptly.
    let stderr_pipe = child.stderr.take();
    let stderr_handle = std::thread::spawn(move || -> Vec<u8> {
        use std::io::Read;
        let mut buf = Vec::new();
        if let Some(mut pipe) = stderr_pipe {
            let _ = pipe.read_to_end(&mut buf).ok();
        }
        buf
    });
    let started_at = std::time::Instant::now();
    let mut exit_status = None;
    let mut abort_reason: Option<(&'static str, String)> = None;
    loop {
        if cancel_flag.load(Ordering::Acquire) {
            let _ = child.kill().ok();
            let _ = child.wait().ok();
            abort_reason = Some((
                "AERIS_BUILD_CANCELLED",
                "compilation cancelled by a newer build".to_string(),
            ));
            break;
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                exit_status = Some(status);
                break;
            }
            Ok(None) => {
                if started_at.elapsed() >= RUSTC_BUILD_TIMEOUT {
                    let _ = child.kill().ok();
                    let _ = child.wait().ok();
                    abort_reason = Some((
                        "AERIS_RUSTC_TIMEOUT",
                        format!(
                            "rustc compilation exceeded {}s timeout",
                            RUSTC_BUILD_TIMEOUT.as_secs()
                        ),
                    ));
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            Err(err) => {
                let _ = child.kill().ok();
                abort_reason = Some((
                    "AERIS_RUSTC_SPAWN",
                    format!("failed waiting on rustc: {err}"),
                ));
                break;
            }
        }
    }
    if supersede_active_ui_build
        && let Ok(mut guard) = ACTIVE_BUILD_SLOT.lock()
        && guard
            .as_ref()
            .is_some_and(|active| active.build_id == nonce)
    {
        *guard = None;
    }
    let stderr_bytes = stderr_handle.join().unwrap_or_default();
    if let Some((code, msg)) = abort_reason {
        cleanup(&build_dir);
        return Err(vec![StudyDiagnostic {
            severity: StudyDiagnosticSeverity::Error,
            line: 1,
            column: 1,
            code: Some(code.to_string()),
            message: msg,
        }]);
    }
    let Some(status) = exit_status else {
        cleanup(&build_dir);
        return Err(vec![StudyDiagnostic {
            severity: StudyDiagnosticSeverity::Error,
            line: 1,
            column: 1,
            code: Some("AERIS_RUSTC_SPAWN".to_string()),
            message: "rustc exited without a status".to_string(),
        }]);
    };

    if !status.success() {
        let stderr = String::from_utf8_lossy(&stderr_bytes);
        let diags = parse_rustc_json_diagnostics(&stderr);
        cleanup(&build_dir);
        return Err(diags);
    }

    let wasm_bytes = match fs::read(&out_wasm_path) {
        Ok(bytes) => bytes,
        Err(err) => {
            cleanup(&build_dir);
            return Err(vec![StudyDiagnostic {
                severity: StudyDiagnosticSeverity::Error,
                line: 1,
                column: 1,
                code: Some("AERIS_BUILD_IO".to_string()),
                message: format!("failed to read compiled wasm artifact: {err}"),
            }]);
        }
    };
    cleanup(&build_dir);

    let compiled = CompiledWasmStudy::from_bytes(&wasm_bytes, StudySandboxLimits::default())
        .map_err(|err| {
            vec![StudyDiagnostic {
                severity: StudyDiagnosticSeverity::Error,
                line: 1,
                column: 1,
                code: Some("AERIS_SANDBOX_REJECTED".to_string()),
                message: err.to_string(),
            }]
        })?;

    if let Some(project_store) = store {
        let cache_dir = project_store.root.join(ARTIFACT_CACHE_DIR_NAME);
        if fs::create_dir_all(&cache_dir).is_ok() {
            let slug = cache_key.cache_slug();
            let stored = StoredCacheKey {
                policy_version: STUDY_TOOLCHAIN_POLICY_VERSION,
                sdk_compatibility_epoch: cache_key.sdk_compatibility_epoch,
                sandbox_abi_version: STUDY_SANDBOX_ABI_VERSION,
                toolchain_identity: cache_key.toolchain_identity.clone(),
                target_triple: cache_key.target_triple.clone(),
                source_sha256: cache_key.source_sha256.clone(),
                lockfile_sha256: cache_key.lockfile_sha256.clone(),
            };
            let _ = atomic_write(&cache_dir.join(format!("{slug}.wasm")), &wasm_bytes).ok();
            if let Ok(json) = serde_json::to_string_pretty(&stored) {
                let _ = atomic_write(&cache_dir.join(format!("{slug}.json")), json.as_bytes()).ok();
            }
        }
    }

    Ok(CompiledStudyArtifact {
        artifact_sha256: bytes_sha256_hex(&wasm_bytes),
        source_sha256: user_source_sha,
        toolchain_identity,
        wasm_bytes,
        compiled,
    })
}

/// Runs static sandbox validation, compiles to WASM when the dev pack is ready, and executes
/// the compiled study inside `wasmi` against a deterministic offline market preview fixture
/// without opening any provider session.
#[must_use]
#[allow(clippy::too_many_lines, clippy::cast_precision_loss)]
pub(crate) fn run_offline_preview_check(
    source: &str,
    preset: PreviewFixturePreset,
) -> (Vec<StudyDiagnostic>, String, Option<WasmStudyTelemetry>) {
    let fixture = StudyPreviewFixture::generate(preset, 120, 60);
    let spec = parse_study_source_spec(source, "Preview");
    let limits = StudySandboxLimits::default();
    match compile_study_source_to_wasm(source) {
        Ok(artifact) => {
            let preview_of = spec
                .capabilities
                .has(StudyCapabilities::ORDER_FLOW)
                .then(|| {
                    aeris_study_sdk::wasm_runtime::aggregate_order_flow_columns(&fixture.bars, None)
                });
            let preview_liq: Vec<aeris_study_sdk::wasm_runtime::WasmVenueLiquidationColumns> =
                if spec.capabilities.has(StudyCapabilities::LIQUIDATIONS) {
                    let n = fixture.bars.len();
                    (0..3usize)
                        .map(|v_idx| {
                            let scale = (v_idx + 1) as f64;
                            aeris_study_sdk::wasm_runtime::WasmVenueLiquidationColumns {
                                venue_id: format!("venue_{v_idx}"),
                                long_usd: (0..n)
                                    .map(|i| {
                                        if (i + v_idx) % 2 == 0 {
                                            120_000.0 * scale * (1.0 + ((i % 7) as f64) * 0.5)
                                        } else {
                                            0.0
                                        }
                                    })
                                    .collect(),
                                short_usd: (0..n)
                                    .map(|i| {
                                        if (i + v_idx) % 3 != 0 {
                                            160_000.0 * scale * (1.0 + ((i % 5) as f64) * 0.6)
                                        } else {
                                            0.0
                                        }
                                    })
                                    .collect(),
                                long_contracts: vec![2.0 * scale; n],
                                short_contracts: vec![2.5 * scale; n],
                            }
                        })
                        .collect()
                } else {
                    Vec::new()
                };
            let preview_meta = aeris_study_sdk::wasm_runtime::WasmStudyMeta {
                timeframe_seconds: 60,
                price_scale: fixture.bars.price_scale,
                quantity_scale: fixture.bars.quantity_scale,
                is_realtime: false,
                is_confirmed_bar: true,
                is_new_bar: false,
                symbol: "PREVIEW".to_string(),
                ..Default::default()
            };
            let preview_footprint =
                spec.capabilities
                    .has(StudyCapabilities::FOOTPRINT)
                    .then(|| {
                        let n = fixture.bars.len();
                        let mut bar_offsets = Vec::with_capacity(n + 1);
                        let mut has_data = vec![0_u8; n];
                        let mut level_steps = vec![0.0_f64; n];
                        let mut prices = Vec::new();
                        let mut buy_vols = Vec::new();
                        let mut sell_vols = Vec::new();
                        let step = 10_f64.powi(-i32::from(fixture.bars.price_scale));
                        bar_offsets.push(0_u32);
                        for i in 0..n {
                            if i + 32 >= n {
                                let px = aeris_study_sdk::fixed_point_to_f64(
                                    fixture.bars.close[i],
                                    fixture.bars.price_scale,
                                )
                                .unwrap_or(100.0);
                                let vol = aeris_study_sdk::fixed_point_to_f64(
                                    fixture.bars.volume[i],
                                    fixture.bars.quantity_scale,
                                )
                                .unwrap_or(10.0)
                                .max(1.0);
                                has_data[i] = 1;
                                level_steps[i] = step;
                                prices.push(px);
                                buy_vols.push(vol * 0.55);
                                sell_vols.push(vol * 0.45);
                            }
                            bar_offsets.push(u32::try_from(prices.len()).unwrap_or(u32::MAX));
                        }
                        aeris_study_sdk::wasm_runtime::WasmFootprintSoa {
                            bar_offsets,
                            has_data,
                            level_steps,
                            prices,
                            buy_vols,
                            sell_vols,
                        }
                    });
            let (preview_recent_trades, preview_tape_profile) =
                if spec.capabilities.has(StudyCapabilities::ORDER_FLOW) {
                    let n = fixture.bars.len();
                    let count = n.min(32);
                    let mut packed = Vec::with_capacity(count * 4);
                    let mut by_price: BTreeMap<i64, (f64, f64, f64, f64)> = BTreeMap::new();
                    for offset in 0..count {
                        let idx = n - 1 - offset;
                        let ts_ms = (fixture.bars.timestamps_unix_nanos[idx] / 1_000_000) as f64;
                        let raw_px = fixture.bars.close[idx];
                        let px =
                            aeris_study_sdk::fixed_point_to_f64(raw_px, fixture.bars.price_scale)
                                .unwrap_or(100.0);
                        let qty = aeris_study_sdk::fixed_point_to_f64(
                            fixture.bars.volume[idx],
                            fixture.bars.quantity_scale,
                        )
                        .unwrap_or(1.0)
                        .max(1.0)
                            / 10.0;
                        let is_buy = raw_px >= fixture.bars.open[idx];
                        let side = if is_buy { 1.0 } else { -1.0 };
                        packed.extend_from_slice(&[ts_ms, px, qty, side]);
                        let entry = by_price.entry(raw_px).or_insert((px, 0.0, 0.0, 0.0));
                        if is_buy {
                            entry.1 += qty;
                        } else {
                            entry.2 += qty;
                        }
                        entry.3 += 1.0;
                    }
                    let mut profile = Vec::with_capacity(by_price.len() * 4);
                    for (px, bv, sv, cnt) in by_price.into_values() {
                        profile.extend_from_slice(&[px, bv, sv, cnt]);
                    }
                    (Some(packed), Some(profile))
                } else {
                    (None, None)
                };
            let preview_extras = aeris_study_sdk::wasm_runtime::WasmExecutionExtras {
                recent_trades: preview_recent_trades,
                tape_profile: preview_tape_profile,
                strategy_config: Some(spec.strategy_config),
                footprint: preview_footprint,
                ..Default::default()
            };
            match artifact.compiled.execute_columnar_complete(
                &fixture.bars,
                spec.outputs.len(),
                &[],
                &[],
                &[],
                preview_of.as_ref(),
                &preview_liq,
                None,
                &preview_meta,
                Some(&preview_extras),
                limits,
            ) {
                Ok(result) => {
                    let primary = result.outputs.first().map_or(&[][..], Vec::as_slice);
                    let finite_count = primary.iter().filter(|v| v.is_some()).count();
                    let last_label = primary
                        .iter()
                        .rev()
                        .find_map(|v| *v)
                        .map_or_else(|| "NaN".to_string(), |v| format!("{v:.2}"));
                    #[allow(clippy::cast_precision_loss)]
                    let elapsed_ms = (result.elapsed_micros as f64) / 1000.0;
                    let summary = format!(
                        "WASM Preview [{preset:?}]: {} series, {finite_count}/{} pts, last={last_label}, {elapsed_ms:.2}ms, fuel={}",
                        result.outputs.len(),
                        fixture.bars.len(),
                        result.fuel_consumed
                    );
                    let telemetry = WasmStudyTelemetry {
                        fuel_consumed: result.fuel_consumed,
                        fuel_limit: limits.max_instruction_fuel,
                        elapsed_micros: result.elapsed_micros,
                        bar_count: fixture.bars.len(),
                        scene_object_count: result.scene_object_count,
                        alert_count: result.alerts.len(),
                        logs: result.logs,
                        strategy_report: result.strategy_report,
                    };
                    (Vec::new(), summary, Some(telemetry))
                }
                Err(err) => (
                    vec![StudyDiagnostic {
                        severity: StudyDiagnosticSeverity::Error,
                        line: 1,
                        column: 1,
                        code: Some("AERIS_WASM_TRAP".to_string()),
                        message: err.to_string(),
                    }],
                    format!("WASM Preview [{preset:?}] trapped: {err}"),
                    None,
                ),
            }
        }
        Err(diagnostics) => {
            let summary = format!(
                "Preview [{preset:?}] blocked: {} diagnostic(s) must be fixed",
                diagnostics.len()
            );
            (diagnostics, summary, None)
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
struct StudyProjectBundle {
    bundle_version: u32,
    manifest: StoredManifest,
    source: String,
    source_sha256: String,
    #[serde(default)]
    author: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    sdk_abi_version: u32,
}

fn extract_bundle_metadata(source: &str) -> (Option<String>, Option<String>, Vec<String>) {
    let mut author = None;
    let mut description = None;
    let mut tags = Vec::new();
    for raw in source.lines().take(40) {
        let Some(comment) = raw.trim().strip_prefix("//") else {
            continue;
        };
        let content = comment.trim();
        let lower = content.to_ascii_lowercase();
        if lower.starts_with("@author:") {
            let v = content[8..].trim();
            if !v.is_empty() {
                author = Some(v.chars().take(64).collect());
            }
        } else if lower.starts_with("@description:") {
            let v = content[13..].trim();
            if !v.is_empty() {
                description = Some(v.chars().take(256).collect());
            }
        } else if lower.starts_with("@tags:") {
            tags = content[6..]
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .take(8)
                .map(|s| s.chars().take(32).collect())
                .collect();
        }
    }
    (author, description, tags)
}

/// Serializes one user-authored study project into a portable, integrity-checked JSON bundle
/// (including optional `@author:`, `@description:`, `@tags:` metadata and SDK ABI version).
pub(crate) fn export_project_bundle_json(project: &StudyProject) -> Result<String, String> {
    project
        .manifest
        .validate()
        .map_err(|error| format!("invalid manifest: {error:?}"))?;
    validate_study_source(&project.source).map_err(|error| format!("invalid source: {error:?}"))?;
    let (author, description, tags) = extract_bundle_metadata(&project.source);
    let bundle = StudyProjectBundle {
        bundle_version: STUDY_PROJECT_BUNDLE_VERSION,
        manifest: StoredManifest::from(&project.manifest),
        source_sha256: source_sha256_hex(&project.source),
        source: project.source.clone(),
        author,
        description,
        tags,
        sdk_abi_version: STUDY_SANDBOX_ABI_VERSION,
    };
    serde_json::to_string_pretty(&bundle)
        .map_err(|error| format!("serialize study bundle failed: {error}"))
}

/// Validates and parses a portable JSON study bundle, rejecting tampered SHA-256 digests,
/// unsupported bundle versions, invalid manifests, or oversized sources.
pub(crate) fn import_project_bundle_json(
    raw: &str,
) -> Result<(StudyProjectManifest, String), String> {
    if raw.len() > MAXIMUM_STUDY_SOURCE_BYTES.saturating_add(16 * 1024) {
        return Err("study bundle exceeds maximum allowed size".to_string());
    }
    let bundle: StudyProjectBundle =
        serde_json::from_str(raw).map_err(|error| format!("invalid study bundle JSON: {error}"))?;
    if bundle.bundle_version != STUDY_PROJECT_BUNDLE_VERSION {
        return Err(format!(
            "unsupported study bundle version {}",
            bundle.bundle_version
        ));
    }
    let manifest = StudyProjectManifest::try_from(bundle.manifest)?;
    validate_study_source(&bundle.source)
        .map_err(|error| format!("invalid study source in bundle: {error:?}"))?;
    let actual_sha = source_sha256_hex(&bundle.source);
    if !bundle.source_sha256.eq_ignore_ascii_case(&actual_sha) {
        return Err("study bundle SHA-256 integrity check failed".to_string());
    }
    Ok((manifest, bundle.source))
}

/// Result of one background study validation/build job.
#[cfg(test)]
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct StudyBuildOutcome {
    pub(crate) job_id: u64,
    pub(crate) identifier: String,
    pub(crate) source_sha256: String,
    pub(crate) diagnostics: Vec<StudyDiagnostic>,
    pub(crate) cancelled: bool,
}

/// Bounded, cancellable background validation/build coordinator for Phase L user studies.
///
/// Runs off the GPUI thread with at most one active job at a time; submitting a newer job
/// cooperatively cancels any superseded in-flight job without spawning unbounded threads.
#[cfg(test)]
pub(crate) struct StudyBuildCoordinator {
    next_job_id: u64,
    cancel_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    latest_outcome: std::sync::Arc<std::sync::Mutex<Option<StudyBuildOutcome>>>,
}

#[cfg(test)]
impl StudyBuildCoordinator {
    #[must_use]
    pub(crate) fn new() -> Self {
        Self {
            next_job_id: 1,
            cancel_flag: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            latest_outcome: std::sync::Arc::new(std::sync::Mutex::new(None)),
        }
    }

    /// Cancels any active build job and starts one bounded background validation job.
    pub(crate) fn submit(&mut self, identifier: String, source: String) -> u64 {
        self.cancel_flag
            .store(true, std::sync::atomic::Ordering::Release);
        let job_id = self.next_job_id;
        self.next_job_id = self.next_job_id.saturating_add(1);
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.cancel_flag = std::sync::Arc::clone(&cancel);
        let slot = std::sync::Arc::clone(&self.latest_outcome);
        let _ = std::thread::Builder::new()
            .name(format!("aeris-study-build-{job_id}"))
            .spawn(move || {
                if cancel.load(std::sync::atomic::Ordering::Acquire) {
                    return;
                }
                let diagnostics = validate_study_source_static(&source);
                let source_sha256 = source_sha256_hex(&source);
                let cancelled = cancel.load(std::sync::atomic::Ordering::Acquire);
                let outcome = StudyBuildOutcome {
                    job_id,
                    identifier,
                    source_sha256,
                    diagnostics,
                    cancelled,
                };
                if let Ok(mut guard) = slot.lock() {
                    let should_replace = guard
                        .as_ref()
                        .is_none_or(|existing| outcome.job_id >= existing.job_id);
                    if should_replace {
                        *guard = Some(outcome);
                    }
                }
            })
            .ok();
        job_id
    }

    /// Cooperatively cancels the currently active job.
    pub(crate) fn cancel_active(&self) {
        self.cancel_flag
            .store(true, std::sync::atomic::Ordering::Release);
    }

    /// Takes the newest completed build outcome, if any.
    pub(crate) fn take_outcome(&self) -> Option<StudyBuildOutcome> {
        self.latest_outcome
            .lock()
            .ok()
            .and_then(|mut guard| guard.take())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aeris_study_sdk::project::StudyProjectTemplate;
    use aeris_study_sdk::sandbox::StudySandboxColumnarBars;
    use aeris_study_sdk::wasm_runtime::{
        WasmExecutionExtras, WasmMultiExecutionResult, WasmRunInstance, WasmSandboxError,
        WasmStudyMeta,
    };

    /// One wave over `bars` with only numeric parameters and no secondary inputs.
    fn plain_wave(
        run: &mut WasmRunInstance,
        bars: &StudySandboxColumnarBars,
        output_count: usize,
        params: &[f64],
        meta: &WasmStudyMeta,
        extras: &WasmExecutionExtras,
    ) -> Result<WasmMultiExecutionResult, WasmSandboxError> {
        run.execute_wave(
            bars,
            output_count,
            params,
            &[],
            &[],
            None,
            &[],
            None,
            meta,
            Some(extras),
        )
    }

    /// Exact `f64` for a test row index or count, which stays far below 2^53.
    fn row_f64(row: usize) -> f64 {
        f64::from(u32::try_from(row).expect("test row index fits u32"))
    }

    #[test]
    fn study_project_store_round_trips_projects_and_isolates_corrupt_directories() {
        let root = std::env::temp_dir().join(format!(
            "aeris_study_store_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let _ = fs::remove_dir_all(&root).ok();
        let store = StudyProjectStore::new(&root);

        let mut library = StudyProjectLibrary::new();
        library
            .create_from_template(
                "user.ksr6_custom",
                "KSR6 Custom",
                StudyProjectTemplate::StatelessOverlay,
            )
            .expect("creates project");
        let good_src = library.get("user.ksr6_custom").unwrap().source.clone();
        let digest = source_sha256_hex(&good_src);
        library
            .record_build_success("user.ksr6_custom", digest.clone(), digest)
            .expect("records good build");
        library
            .update_source(
                "user.ksr6_custom",
                "// edited draft\npub fn x() {}".to_string(),
            )
            .expect("updates draft");
        store
            .save_project(library.get("user.ksr6_custom").unwrap())
            .expect("saves project");

        // Inject one corrupt sibling directory to prove isolation.
        let corrupt_dir = root.join(PROJECTS_DIR_NAME).join("user.corrupt");
        fs::create_dir_all(&corrupt_dir).expect("corrupt dir");
        fs::write(corrupt_dir.join(MANIFEST_FILE_NAME), "{not json").expect("corrupt manifest");

        let (mut reloaded, warnings) = store.load_library();
        assert_eq!(warnings.len(), 1);
        assert_eq!(reloaded.len(), 1);
        let project = reloaded
            .get("user.ksr6_custom")
            .expect("valid project loads");
        assert_eq!(project.source, "// edited draft\npub fn x() {}");
        assert_eq!(project.last_good_source.as_deref(), Some(good_src.as_str()));

        reloaded
            .revert_to_last_good("user.ksr6_custom")
            .expect("reverts to persisted last-good source");
        assert_eq!(reloaded.get("user.ksr6_custom").unwrap().source, good_src);

        store
            .delete_project("user.ksr6_custom")
            .expect("deletes cleanly");
        let (after_delete, _) = store.load_library();
        assert!(after_delete.is_empty());
        let _ = fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn static_validator_flags_forbidden_ambient_os_apis_with_line_and_column() {
        let bad = "use std::fs;\nfn calc() {\n    let _ = unsafe { 1 };\n}\n";
        let diagnostics = validate_study_source_static(bad);
        assert_eq!(diagnostics.len(), 2);
        assert_eq!(diagnostics[0].line, 1);
        assert_eq!(diagnostics[0].code.as_deref(), Some("AERIS_NO_FS"));
        assert_eq!(diagnostics[1].line, 3);
        assert_eq!(diagnostics[1].code.as_deref(), Some("AERIS_NO_UNSAFE"));

        let (_, clean_src) = StudyProjectTemplate::StatelessOverlay.scaffold("user.clean", "Clean");
        assert_eq!(
            validate_study_source_static(&clean_src),
            [] as [aeris_study_sdk::project::StudyDiagnostic; 0]
        );
    }

    #[test]
    fn study_project_bundle_round_trips_and_rejects_tampered_digest() {
        let mut library = StudyProjectLibrary::new();
        library
            .create_from_template(
                "user.portable",
                "Portable",
                StudyProjectTemplate::AlertStudy,
            )
            .expect("creates project");
        let project = library.get("user.portable").unwrap();
        let exported = export_project_bundle_json(project).expect("exports bundle");
        let (manifest, source) = import_project_bundle_json(&exported).expect("imports bundle");
        assert_eq!(manifest.identifier, "user.portable");
        assert_eq!(source, project.source);

        let tampered = exported
            .replace("Portable", "Tampered")
            .replace(&source_sha256_hex(&project.source), &"0".repeat(64));
        assert!(import_project_bundle_json(&tampered).is_err());
    }

    #[test]
    fn study_build_coordinator_runs_off_thread_and_produces_latest_outcome() {
        let mut coordinator = StudyBuildCoordinator::new();
        let (_, clean_src) = StudyProjectTemplate::StatelessOverlay.scaffold("user.bg", "BG");
        let job_id = coordinator.submit("user.bg".to_string(), clean_src);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let outcome = loop {
            if let Some(outcome) = coordinator.take_outcome() {
                break outcome;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "background build job timed out"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        assert_eq!(outcome.job_id, job_id);
        assert_eq!(
            outcome.diagnostics,
            [] as [aeris_study_sdk::project::StudyDiagnostic; 0]
        );
        assert!(!outcome.cancelled);
        coordinator.cancel_active();
    }

    #[test]
    fn artifact_cache_pruning_removes_stale_entries_and_preview_check_validates_source() {
        let root = std::env::temp_dir().join(format!(
            "aeris_study_cache_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let _ = fs::remove_dir_all(&root).ok();
        let store = StudyProjectStore::new(&root);
        let cache_dir = root.join(PROJECTS_DIR_NAME).join(ARTIFACT_CACHE_DIR_NAME);
        fs::create_dir_all(&cache_dir).expect("cache dir");

        let fresh = StoredCacheKey {
            policy_version: aeris_study_sdk::toolchain::STUDY_TOOLCHAIN_POLICY_VERSION,
            sdk_compatibility_epoch: aeris_study_sdk::STUDY_SDK_COMPATIBILITY_EPOCH,
            sandbox_abi_version: aeris_study_sdk::sandbox::STUDY_SANDBOX_ABI_VERSION,
            toolchain_identity: "rustc 1.99.0".to_string(),
            target_triple: STUDY_SANDBOX_TARGET_TRIPLE.to_string(),
            source_sha256: "a".repeat(64),
            lockfile_sha256: "b".repeat(64),
        };
        let stale = StoredCacheKey {
            sdk_compatibility_epoch: aeris_study_sdk::STUDY_SDK_COMPATIBILITY_EPOCH + 1,
            ..fresh.clone()
        };
        fs::write(
            cache_dir.join("fresh.json"),
            serde_json::to_string(&fresh).unwrap(),
        )
        .unwrap();
        fs::write(
            cache_dir.join("stale.json"),
            serde_json::to_string(&stale).unwrap(),
        )
        .unwrap();

        assert_eq!(store.prune_stale_artifact_cache("rustc 1.99.0"), 1);
        assert!(cache_dir.join("fresh.json").exists());
        assert!(!cache_dir.join("stale.json").exists());

        let (_, clean_src) = StudyProjectTemplate::StatelessOverlay.scaffold("user.prev", "Prev");
        let (diags, summary, telemetry) =
            run_offline_preview_check(&clean_src, PreviewFixturePreset::Uptrend);
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        assert!(
            summary.contains("120/120 pts"),
            "unexpected summary: {summary}"
        );
        assert!(telemetry.is_some());

        let _ = fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn controlled_rustc_compiles_all_templates_to_zero_authority_wasm_and_traps_infinite_loops() {
        let fixture = StudyPreviewFixture::generate(PreviewFixturePreset::Uptrend, 40, 60);
        for template in [
            StudyProjectTemplate::StatelessOverlay,
            StudyProjectTemplate::StatefulRecursive,
            StudyProjectTemplate::MultiTimeframe,
            StudyProjectTemplate::DrawingTableDashboard,
            StudyProjectTemplate::AlertStudy,
        ] {
            let (_, src) = template.scaffold("user.tpl", "Template");
            let artifact = compile_study_source_to_wasm(&src).unwrap_or_else(|diags| {
                panic!("template {template:?} failed to compile: {diags:?}")
            });
            assert_ne!(artifact.wasm_bytes, [] as [u8; 0]);
            assert_eq!(artifact.artifact_sha256.len(), 64);
            let result = artifact
                .compiled
                .execute_columnar(&fixture.bars, StudySandboxLimits::default())
                .unwrap_or_else(|err| panic!("template {template:?} failed to execute: {err}"));
            assert_eq!(result.values.len(), 40);
            assert!(result.fuel_consumed > 0);
        }

        // Syntax/type error produces structured rustc JSON diagnostic with exact line number.
        let broken = "pub fn calculate(_o: &[f64], _h: &[f64], _l: &[f64], _c: &[f64], _v: &[f64], out: &mut [f64]) {\n    out[0] = \"not_a_float\";\n}\n";
        let diags = compile_study_source_to_wasm(broken).expect_err("type error must fail");
        assert_ne!(diags, [] as [aeris_study_sdk::project::StudyDiagnostic; 0]);
        assert_eq!(diags[0].line, 2);
        assert_eq!(diags[0].code.as_deref(), Some("E0308"));

        // Infinite loop compiles, then deterministically traps on fuel exhaustion during execution.
        let loopy = "pub fn calculate(_o: &[f64], _h: &[f64], _l: &[f64], _c: &[f64], _v: &[f64], _out: &mut [f64]) { loop {} }";
        let (loop_diags, loop_summary, loop_telemetry) =
            run_offline_preview_check(loopy, PreviewFixturePreset::Uptrend);
        assert_eq!(loop_diags.len(), 1);
        assert_eq!(loop_diags[0].code.as_deref(), Some("AERIS_WASM_TRAP"));
        assert!(loop_summary.contains("fuel"), "summary: {loop_summary}");
        assert!(loop_telemetry.is_none());
    }

    #[test]
    fn phase_1_wasm_prelude_ta_time_syminfo_alerts_and_logs_execute_end_to_end() {
        let source = r#"
// @pane: price
// @output: ema | EMA 10 | line | #38bdf8
// @output: vwap | Session VWAP | line | #f59e0b
// @output: rsi | RSI 14 | line | #22c55e
pub fn calculate_multi(
    _open: &[f64],
    high: &[f64],
    low: &[f64],
    close: &[f64],
    volume: &[f64],
    outs: &mut [&mut [f64]],
) {
    let ema10 = super::ta::ema(close, 10);
    let svwap = super::ta::session_vwap(high, low, close, volume);
    let rsi14 = super::ta::rsi(close, 14);
    outs[0].copy_from_slice(&ema10);
    outs[1].copy_from_slice(&svwap);
    outs[2].copy_from_slice(&rsi14);

    let last = close.len().saturating_sub(1);
    let ts = super::time(last);
    let (h, m, _s) = super::bar_time_hms(last);
    let tf = super::syminfo::timeframe_seconds();
    super::log_info(&format!("ts={ts} hms={h:02}:{m:02} tf={tf}s"));
    super::log_warn("sample warning");
    super::emit_alert(
        last,
        "phase1_signal",
        "EMA + VWAP ready",
        super::ALERT_ONCE_PER_BAR_CLOSE,
    );
}
"#;
        let (diags, summary, telemetry) =
            run_offline_preview_check(source, PreviewFixturePreset::Uptrend);
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        assert!(summary.contains("3 series"), "summary: {summary}");
        let telemetry = telemetry.expect("telemetry must be populated");
        assert!(telemetry.fuel_consumed > 0);
        assert_eq!(telemetry.bar_count, 120);
        assert_eq!(telemetry.alert_count, 1);
        assert_eq!(telemetry.logs.len(), 2);
        assert!(telemetry.logs[0].message.contains("tf=60s"));
        assert!(!telemetry.logs[0].message.contains("ts=0 "));
        assert_eq!(telemetry.logs[1].message, "sample warning");
    }

    #[test]
    fn phase_2_typed_inputs_per_point_colors_box_text_line_fill_and_plot_shape_work() {
        let source = r#"
// @pane: price
// @input: len | int | 14 | Length | min=2 | max=200 | step=1 | group=Core | tooltip=MA period
// @input: src | source | hlc3 | Price Source | group=Core
// @input: mode | choice | EMA | Mode | options=SMA,EMA,RMA | group=Core
// @input: bull_col | color | #22c55eff | Bull Color | group=Style
// @input: tf | timeframe | 15m | Higher TF | group=MTF
// @input: sess | session | 09:30-16:00 | Session | group=MTF
// @output: ma | Dynamic MA | area | #22c55e
pub fn calculate(
    open: &[f64],
    high: &[f64],
    low: &[f64],
    close: &[f64],
    volume: &[f64],
    out: &mut [f64],
) {
    let len = super::param_int(0, 14).max(2) as usize;
    let src = super::param_source(1, open, high, low, close, volume);
    let mode = super::param_str(2, "EMA");
    let bull = super::param_color(3, super::rgba(0x22c55e, 255));
    let series = match mode.as_str() {
        "SMA" => super::ta::sma(&src, len),
        "RMA" => super::ta::rma(&src, len),
        _ => super::ta::ema(&src, len),
    };
    out.copy_from_slice(&series);
    for i in 1..out.len() {
        let c = if out[i] >= out[i - 1] { bull } else { super::rgba(0xef4444, 255) };
        super::set_plot_color(0, i, c);
    }
    let last = close.len().saturating_sub(1);
    super::draw_box_text(
        (last.saturating_sub(10)) as f64,
        high[last],
        last as f64,
        low[last],
        bull,
        super::rgba(0x22c55e, 48),
        1,
        super::LINE_DASHED,
        super::rgba(0xffffff, 255),
        "ZONE",
    );
    let l1 = super::draw_line(0.0, high[last], last as f64, high[last], bull, 1, super::LINE_SOLID, super::EXTEND_NONE);
    let l2 = super::draw_line(0.0, low[last], last as f64, low[last], bull, 1, super::LINE_SOLID, super::EXTEND_NONE);
    super::draw_line_fill(l1, l2, super::rgba(0x22c55e, 32));
    super::plot_shape(last, super::LOC_BELOW_BAR, 0.0, super::LABEL_TRIANGLE_UP, bull, super::rgba(0xffffff, 255), "BUY");
}
"#;
        let spec = parse_study_source_spec(source, "Phase2");
        assert_eq!(spec.inputs.len(), 7);
        assert!(spec.capabilities.has(StudyCapabilities::PER_POINT_COLORS));
        assert_eq!(spec.outputs[0].plot, StudyPlotKind::Area);
        assert_eq!(spec.inputs[0].presentation.group.as_deref(), Some("Core"));
        assert_eq!(
            spec.inputs[0].presentation.description.as_deref(),
            Some("MA period")
        );

        let (diags, summary, telemetry) =
            run_offline_preview_check(source, PreviewFixturePreset::Uptrend);
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        assert!(summary.contains("1 series"), "summary: {summary}");
        let telemetry = telemetry.expect("telemetry present");
        assert_eq!(telemetry.scene_object_count, 4); // box + 2 lines + shape
    }

    #[test]
    fn phase_3_mtf_multi_symbol_and_order_flow_compile_and_execute_in_wasm() {
        let source = r"
// @pane: separate
// @request_tf: htf | 15m | confirmed | carry
// @request_symbol: bench | SPY | 1D
// @require: order_flow
// @output: rs | Relative Strength | line | #38bdf8
// @output: cvd | CVD | line | #22c55e
pub fn calculate_multi(
    _open: &[f64],
    _high: &[f64],
    _low: &[f64],
    close: &[f64],
    _volume: &[f64],
    outs: &mut [&mut [f64]],
) {
    let n = close.len();
    for i in 0..n {
        let htf_c = super::sec_close(0, i);
        outs[0][i] = if htf_c.is_finite() && htf_c > 0.0 {
            close[i] / htf_c
        } else {
            f64::NAN
        };
    }
    let cvd = super::of::cvd(n);
    outs[1].copy_from_slice(&cvd);
}
";
        let spec = parse_study_source_spec(source, "Phase3");
        assert_eq!(spec.secondary_requests.len(), 2);
        assert_eq!(spec.secondary_requests[0].alias, "htf");
        assert_eq!(spec.secondary_requests[1].symbol.as_deref(), Some("SPY"));
        assert!(spec.capabilities.has(StudyCapabilities::ORDER_FLOW));

        let artifact = compile_study_source_to_wasm(source).expect("Phase 3 study compiles");
        let fixture = StudyPreviewFixture::generate(PreviewFixturePreset::Uptrend, 20, 60);
        let n = fixture.bars.len();
        let secondary = aeris_study_sdk::wasm_runtime::WasmAlignedSecondary {
            open: vec![100.0; n],
            high: vec![105.0; n],
            low: vec![95.0; n],
            close: vec![100.0; n],
            volume: vec![1000.0; n],
        };
        let order_flow = aeris_study_sdk::wasm_runtime::WasmOrderFlowColumns {
            buy_vol: vec![30.0; n],
            sell_vol: vec![10.0; n],
            delta: vec![20.0; n],
            trade_count: vec![5.0; n],
            poc: vec![101.0; n],
            ..Default::default()
        };
        let result = artifact
            .compiled
            .execute_columnar_extended(
                &fixture.bars,
                2,
                &[],
                &[],
                &[secondary],
                Some(&order_flow),
                None,
                &aeris_study_sdk::wasm_runtime::WasmStudyMeta::default(),
                StudySandboxLimits::default(),
            )
            .expect("Phase 3 extended execution succeeds");
        assert_eq!(result.outputs.len(), 2);
        assert!(result.outputs[0][0].is_some());
        // CVD of constant delta=20.0 over 20 bars -> bar 19 = 400.0
        let last_cvd = result.outputs[1][n - 1].expect("finite CVD");
        assert!((last_cvd - 400.0).abs() < 1e-6, "got {last_cvd}");
    }

    #[test]
    fn phase_4_incremental_on_bar_beats_full_recompute_by_10x_and_survives_5000_ticks() {
        let source = r"
// @pane: price
// @output: ema | Fast Incremental EMA | line | #38bdf8
use std::sync::atomic::{AtomicU64, Ordering};

static EMA_STATE: AtomicU64 = AtomicU64::new(f64::NAN.to_bits());

pub fn on_bar(
    bar_idx: usize,
    _is_new_bar: bool,
    _is_confirmed: bool,
    _open: f64,
    _high: f64,
    _low: f64,
    close: f64,
    _volume: f64,
    out: &mut [f64],
) {
    let alpha = 2.0 / 21.0;
    let prev = if bar_idx == 0 {
        f64::NAN
    } else {
        f64::from_bits(EMA_STATE.load(Ordering::Relaxed))
    };
    let next = if prev.is_finite() {
        alpha * close + (1.0 - alpha) * prev
    } else {
        close
    };
    EMA_STATE.store(next.to_bits(), Ordering::Relaxed);
    out[0] = next;
}
";
        let artifact = compile_study_source_to_wasm(source).expect("incremental study compiles");
        assert!(artifact.compiled.supports_incremental());

        let fixture = StudyPreviewFixture::generate(PreviewFixturePreset::Uptrend, 1_000, 60);
        let full = artifact
            .compiled
            .execute_columnar_outputs(&fixture.bars, 1, StudySandboxLimits::default())
            .expect("full 1000-bar recompute succeeds");

        let mut inst = artifact
            .compiled
            .instantiate_incremental(
                &[],
                &[],
                &aeris_study_sdk::wasm_runtime::WasmStudyMeta::default(),
                StudySandboxLimits::default(),
            )
            .expect("incremental instance initializes");

        let (vals, tick_fuel) = inst
            .step_bar(
                1_000,
                true,
                true,
                150.0,
                152.0,
                149.0,
                151.0,
                100.0,
                999_000_000_000,
                1,
            )
            .expect("single incremental tick succeeds");
        assert!(vals[0].is_some());
        assert!(
            full.fuel_consumed > tick_fuel * 10,
            "expected >10x fuel savings: full={} vs single_tick={}",
            full.fuel_consumed,
            tick_fuel
        );

        // 5,000-tick soak test inside the same persistent store (bounded memory & fuel reset)
        for tick in 0..5_000_u32 {
            let price = 150.0 + f64::from(tick) * 0.01;
            let (out, _) = inst
                .step_bar(
                    1_000 + tick as usize,
                    true,
                    true,
                    price,
                    price + 1.0,
                    price - 1.0,
                    price,
                    50.0,
                    1_000_000_000_000 + i64::from(tick) * 60_000_000_000,
                    1,
                )
                .expect("soak tick must succeed without memory growth or fuel leak");
            assert!(out[0].is_some());
        }
    }

    #[test]
    fn phase_5_wasm_strategy_backtest_computes_report_and_emits_chart_markers() {
        let source = r#"
// @pane: price
// @output: fast | Fast EMA | line | #38bdf8
// @output: slow | Slow EMA | line | #f59e0b
pub fn calculate_multi(
    _open: &[f64],
    _high: &[f64],
    _low: &[f64],
    close: &[f64],
    _volume: &[f64],
    outs: &mut [&mut [f64]],
) {
    let fast = super::ta::ema(close, 5);
    let slow = super::ta::ema(close, 15);
    outs[0].copy_from_slice(&fast);
    outs[1].copy_from_slice(&slow);
    for i in 15..close.len() {
        if i == 20 {
            super::strategy::entry(i, "Long1", true, 10.0);
        } else if i == 60 {
            super::strategy::close(i, "Long1");
        } else if i == 70 {
            super::strategy::entry(i, "Long2", true, 10.0);
        } else if i == 110 {
            super::strategy::close_all(i);
        }
    }
}
"#;
        let (diags, _summary, telemetry) =
            run_offline_preview_check(source, PreviewFixturePreset::Uptrend);
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let telemetry = telemetry.expect("telemetry must exist");
        let report = telemetry
            .strategy_report
            .expect("strategy_report must be populated");
        assert_eq!(report.total_trades, 2);
        assert!(
            report.net_profit > 0.0,
            "uptrend longs should profit: {report:?}"
        );
        assert!(
            telemetry.scene_object_count >= 4,
            "expected entry/exit chart markers"
        );
    }

    #[test]
    fn phase_6_libraries_version_history_and_formatting_work_end_to_end() {
        let root = std::env::temp_dir().join(format!(
            "aeris_study_phase6_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let _ = fs::remove_dir_all(&root).ok();
        let store = StudyProjectStore::new(&root);

        // 1. Create a reusable library project `user.math_lib`
        let mut library = StudyProjectLibrary::new();
        library
            .create_from_template(
                "user.math_lib",
                "Math Lib",
                StudyProjectTemplate::StatelessOverlay,
            )
            .expect("creates library project");
        library
            .update_source(
                "user.math_lib",
                "pub fn midpoint(a: f64, b: f64) -> f64 { (a + b) * 0.5 }\n".to_string(),
            )
            .expect("updates library source");
        store
            .save_project(library.get("user.math_lib").unwrap())
            .expect("saves library");

        // 2. Compile a consumer study importing `// @use: user.math_lib`
        let consumer = r"
// @use: user.math_lib
// @pane: price
pub fn calculate(_o: &[f64], high: &[f64], low: &[f64], _c: &[f64], _v: &[f64], out: &mut [f64]) {
    for i in 0..out.len() {
        out[i] = super::math_lib::midpoint(high[i], low[i]);
    }
}
";
        let artifact = compile_study_source_to_wasm_with_store(consumer, Some(&store))
            .expect("consumer study with @use library compiles");
        let fixture = StudyPreviewFixture::generate(PreviewFixturePreset::Uptrend, 10, 60);
        let res = artifact
            .compiled
            .execute_columnar(&fixture.bars, StudySandboxLimits::default())
            .expect("consumer study executes");
        assert_eq!(res.values.len(), 10);
        assert!(res.values[9].is_some());

        // 3. Bounded version history save/list/load (capped at 16)
        for v in 0..20 {
            let _ = store
                .save_history_snapshot("user.math_lib", &format!("// v{v}\npub fn x() {{}}\n"))
                .expect("saves snapshot");
        }
        let snaps = store.list_history_snapshots("user.math_lib");
        assert_eq!(snaps.len(), MAXIMUM_HISTORY_SNAPSHOTS);
        let newest = store
            .load_history_snapshot("user.math_lib", &snaps[0])
            .expect("loads newest snapshot");
        assert!(newest.contains("// v19"));

        // 4. Formatter produces clean indented Rust code
        let ugly = "pub fn f() {\nlet x = 1;\n}";
        let formatted = format_study_source(ugly);
        assert!(formatted.contains("    let x = 1;"));

        let _ = fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn phase_7_bundle_metadata_and_wasm_scanner_work_end_to_end() {
        let mut library = StudyProjectLibrary::new();
        library
            .create_from_template(
                "user.momentum_scan",
                "Momentum Scan",
                StudyProjectTemplate::StatelessOverlay,
            )
            .expect("creates project");
        let src = r"
// @author: Aeris Quant
// @description: Momentum scanner using built-in RSI
// @tags: momentum, rsi, scanner
pub fn calculate(_o: &[f64], _h: &[f64], _l: &[f64], close: &[f64], _v: &[f64], out: &mut [f64]) {
    let rsi = super::ta::rsi(close, 14);
    out.copy_from_slice(&rsi);
}
";
        library
            .update_source("user.momentum_scan", src.to_string())
            .expect("updates source");
        let project = library.get("user.momentum_scan").unwrap();
        let json = export_project_bundle_json(project).expect("exports bundle with metadata");
        assert!(json.contains("\"author\": \"Aeris Quant\""));
        assert!(json.contains("\"momentum\""));
        let (manifest, restored_src) =
            import_project_bundle_json(&json).expect("imports v1+metadata bundle");
        assert_eq!(manifest.identifier, "user.momentum_scan");
        assert_eq!(restored_src, src);

        // Run custom WASM study scanner across uptrend & downtrend symbols
        let artifact = compile_study_source_to_wasm(src).expect("scanner study compiles");
        let up = StudyPreviewFixture::generate(PreviewFixturePreset::Uptrend, 40, 60);
        let range = StudyPreviewFixture::generate(PreviewFixturePreset::RangeBound, 40, 60);
        let summary = aeris_study_sdk::scanner::evaluate_wasm_scan(
            &artifact.compiled,
            1,
            &[],
            &[],
            aeris_study_sdk::scanner::WasmScanPredicate::GreaterThan {
                output_index: 0,
                threshold: 60.0,
            },
            &[
                aeris_study_sdk::scanner::WasmScanSymbolInput {
                    symbol: "BULL",
                    bars: &up.bars,
                },
                aeris_study_sdk::scanner::WasmScanSymbolInput {
                    symbol: "RANGE",
                    bars: &range.bars,
                },
            ],
            None,
        );
        assert_eq!(summary.scanned_symbols, 2);
        assert_eq!(summary.failed_symbols, 0);
        assert_eq!(summary.matches.len(), 1);
        assert_eq!(summary.matches[0].symbol, "BULL");
    }

    #[test]
    fn wasm_study_survives_restart_restore_and_executes_1000_bars_within_budget() {
        let root = std::env::temp_dir().join(format!(
            "aeris_study_restart_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let _ = fs::remove_dir_all(&root).ok();
        let store = StudyProjectStore::new(&root);

        let mut library = StudyProjectLibrary::new();
        library
            .create_from_template(
                "user.restart_ema",
                "Restart EMA",
                StudyProjectTemplate::StatefulRecursive,
            )
            .expect("creates project");
        let src = library.get("user.restart_ema").unwrap().source.clone();

        let build_start = std::time::Instant::now();
        let artifact = compile_study_source_to_wasm(&src).expect("compiles to wasm");
        let build_elapsed = build_start.elapsed();
        assert!(
            build_elapsed < std::time::Duration::from_secs(15),
            "compile latency too high: {build_elapsed:?}"
        );

        store
            .save_last_good_wasm(
                "user.restart_ema",
                &artifact.source_sha256,
                &artifact.toolchain_identity,
                &artifact.wasm_bytes,
            )
            .expect("saves last_good.wasm");
        library
            .record_build_success(
                "user.restart_ema",
                artifact.source_sha256,
                artifact.artifact_sha256,
            )
            .expect("records build");
        store
            .save_project(library.get("user.restart_ema").unwrap())
            .expect("saves project");

        // Simulate app restart with a fresh StudyProjectStore and restore registration.
        let restarted_store = StudyProjectStore::new(&root);
        let persisted = WorkspaceChartStudyState {
            local_id: 1,
            identifier: "user.restart_ema".to_string(),
            implementation_revision: 1,
            output_identifiers: vec!["value".to_string()],
            visible: true,
            ..WorkspaceChartStudyState::default()
        };
        let series = BarSeriesKey {
            provider_id: "test".to_string(),
            instrument_id: "RESTART".to_string(),
            entitlement_id: "default".to_string(),
            period: aeris_study_sdk::BarPeriod::Time { seconds: 60 },
            definition_version: 1,
        };
        let (compiled, spec) = restarted_store
            .load_compiled_wasm_study(&persisted.identifier)
            .expect("loads compiled wasm study after restart");
        let restored =
            build_wasm_study_registration_from_state(&persisted, &series, &spec, compiled, None);
        assert_eq!(restored.definition.identifier, "user.restart_ema");
        assert!(restored.program.dynamic_calculate.is_some());

        // Measure 1,000-bar wasmi execution latency on the restored artifact.
        let fixture = StudyPreviewFixture::generate(PreviewFixturePreset::Uptrend, 1_000, 60);
        let exec_start = std::time::Instant::now();
        let result = artifact
            .compiled
            .execute_columnar(&fixture.bars, StudySandboxLimits::default())
            .expect("executes 1,000 bars");
        let exec_elapsed = exec_start.elapsed();
        assert_eq!(result.values.len(), 1_000);
        assert!(result.values.last().copied().flatten().is_some());
        assert!(
            exec_elapsed < std::time::Duration::from_secs(2),
            "1,000-bar wasm execution too slow: {exec_elapsed:?}"
        );

        let _ = fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn separate_pane_and_plot_directives_parse_and_compile_advanced_oscillator() {
        let src = r"
// @pane: separate
// @plot: histogram
pub fn calculate(
    open: &[f64],
    high: &[f64],
    low: &[f64],
    close: &[f64],
    volume: &[f64],
    out: &mut [f64],
) {
    let len = 20usize;
    let n = out.len();
    let mut delta = vec![0.0; n];
    for i in 0..n {
        if i + 1 < len {
            out[i] = f64::NAN;
            continue;
        }
        let start = i + 1 - len;
        let mut hh = f64::NEG_INFINITY;
        let mut ll = f64::INFINITY;
        let mut sum_c = 0.0;
        let mut sum_v = 0.0;
        for j in start..=i {
            if high[j] > hh { hh = high[j]; }
            if low[j] < ll { ll = low[j]; }
            sum_c += close[j];
            sum_v += volume[j];
        }
        let mid = 0.5 * (0.5 * (hh + ll) + sum_c / (len as f64));
        let avg_v = (sum_v / (len as f64)).max(1e-9);
        let rel_vol = (volume[i] / avg_v).clamp(0.5, 2.5);
        let body_bias = if close[i] >= open[i] { 1.0 } else { -1.0 };
        delta[i] = (close[i] - mid) * rel_vol + 0.0 * body_bias;

        let mut sx = 0.0;
        let mut sy = 0.0;
        let mut sxx = 0.0;
        let mut sxy = 0.0;
        for k in 0..len {
            let x = k as f64;
            let y = delta[start + k];
            sx += x;
            sy += y;
            sxx += x * x;
            sxy += x * y;
        }
        let lf = len as f64;
        let denom = lf * sxx - sx * sx;
        let slope = if denom.abs() > 1e-12 { (lf * sxy - sx * sy) / denom } else { 0.0 };
        let intercept = (sy - slope * sx) / lf;
        out[i] = intercept + slope * (lf - 1.0);
    }
}
";
        let spec = parse_study_source_spec(src, "Squeeze");
        assert_eq!(spec.pane, StudyPaneTarget::Dedicated { group: 0 });
        assert_eq!(spec.outputs.len(), 1);
        assert_eq!(spec.outputs[0].plot, StudyPlotKind::Histogram);

        let artifact = compile_study_source_to_wasm(src).expect("oscillator compiles to wasm");
        let fixture = StudyPreviewFixture::generate(PreviewFixturePreset::RangeBound, 1_500, 60);
        let res = artifact
            .compiled
            .execute_columnar(&fixture.bars, StudySandboxLimits::default())
            .expect("oscillator executes cleanly over 1,500 bars in wasmi");
        assert_eq!(res.values.len(), 1_500);
        assert!(res.values[0].is_none());
        assert!(res.values[1_499].is_some());
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn multi_output_median_atr_bands_and_fills_compile_and_execute() {
        let hash = "#";
        let src = format!(
            r"
// @pane: price
// @width: 2
// @input: length | int | 3 | Median Length
// @input: atr_length | int | 14 | ATR Length
// @input: atr_mult | float | 2.0 | ATR Multiplier
// @output: median | Median | line | {hash}ef4444
// @output: upper | Upper Band | line | {hash}22c55e
// @output: lower | Lower Band | line | {hash}d946ef
// @output: ema | Median EMA | line | {hash}3b82f6
// @output: bull_fill | Bull Cloud | line | {hash}00000000
// @output: bear_fill | Bear Cloud | line | {hash}00000000
// @fill: 4, 3 | {hash}22c55e33
// @fill: 5, 3 | {hash}d946ef33
// @level: 100.0 | Pivot | dashed | {hash}94a3b880
pub fn calculate_multi(
    _open: &[f64],
    high: &[f64],
    low: &[f64],
    close: &[f64],
    _volume: &[f64],
    outs: &mut [&mut [f64]],
) {{
    let length = (super::param(0, 3.0).round() as usize).clamp(1, 200);
    let atr_len = (super::param(1, 14.0).round() as usize).clamp(1, 200);
    let atr_mult = super::param(2, 2.0).max(0.0);
    let n = close.len();
    if n == 0 || outs.len() < 6 {{
        return;
    }}
    let mut hl2 = vec![0.0_f64; n];
    let mut tr = vec![0.0_f64; n];
    for i in 0..n {{
        hl2[i] = 0.5 * (high[i] + low[i]);
        let hl = high[i] - low[i];
        tr[i] = if i == 0 {{
            hl
        }} else {{
            hl.max((high[i] - close[i - 1]).abs())
                .max((low[i] - close[i - 1]).abs())
        }};
    }}
    let mut rma_atr = f64::NAN;
    let mut ema_med = f64::NAN;
    let alpha_ema = 2.0 / (length as f64 + 1.0);
    let mut win = vec![0.0_f64; length];
    for i in 0..n {{
        if i + 1 < atr_len {{
            rma_atr = f64::NAN;
        }} else if i + 1 == atr_len {{
            let mut sum = 0.0;
            for j in 0..atr_len {{
                sum += tr[j];
            }}
            rma_atr = sum / (atr_len as f64);
        }} else {{
            rma_atr = (rma_atr * (atr_len as f64 - 1.0) + tr[i]) / (atr_len as f64);
        }}
        if i + 1 < length {{
            continue;
        }}
        let start = i + 1 - length;
        win.copy_from_slice(&hl2[start..=i]);
        win.sort_by(|a, b| a.total_cmp(b));
        let rank_idx = ((0.5 * (length as f64)).ceil() as usize).saturating_sub(1).min(length - 1);
        let median = win[rank_idx];
        ema_med = if !ema_med.is_finite() {{
            median
        }} else {{
            alpha_ema * median + (1.0 - alpha_ema) * ema_med
        }};
        outs[0][i] = median;
        if rma_atr.is_finite() {{
            let band = atr_mult * rma_atr;
            outs[1][i] = median + band;
            outs[2][i] = median - band;
        }}
        outs[3][i] = ema_med;
        if median > ema_med {{
            outs[4][i] = median;
            outs[5][i] = f64::NAN;
        }} else {{
            outs[4][i] = f64::NAN;
            outs[5][i] = median;
        }}
    }}
}}
"
        );
        let spec = parse_study_source_spec(&src, "Median");
        assert_eq!(spec.pane, StudyPaneTarget::Price);
        assert_eq!(spec.line_width, 2);
        assert_eq!(spec.inputs.len(), 4);
        assert_eq!(spec.inputs[0].identifier, "length");
        assert_eq!(spec.inputs[1].identifier, "atr_length");
        assert_eq!(spec.inputs[2].identifier, "atr_mult");
        assert_eq!(spec.outputs.len(), 6);
        assert_eq!(spec.fills.len(), 2);
        assert_eq!(spec.levels.len(), 1);

        let artifact = compile_study_source_to_wasm(&src).expect("median compiles to wasm");
        let fixture = StudyPreviewFixture::generate(PreviewFixturePreset::RangeBound, 120, 60);
        let res_default = artifact
            .compiled
            .execute_columnar_with_params(
                &fixture.bars,
                spec.outputs.len(),
                &[3.0, 14.0, 2.0],
                StudySandboxLimits::default(),
            )
            .expect("multi-output median executes cleanly with default params");
        assert_eq!(res_default.outputs.len(), 6);
        assert!(res_default.outputs[0][119].is_some());
        assert!(res_default.outputs[1][119].is_some());
        assert!(res_default.outputs[2][119].is_some());
        assert!(res_default.outputs[3][119].is_some());

        let res_wider = artifact
            .compiled
            .execute_columnar_with_params(
                &fixture.bars,
                spec.outputs.len(),
                &[3.0, 14.0, 4.0],
                StudySandboxLimits::default(),
            )
            .expect("multi-output median executes cleanly with overridden multiplier");
        let upper_2x = res_default.outputs[1][119].unwrap();
        let upper_4x = res_wider.outputs[1][119].unwrap();
        assert!(
            upper_4x > upper_2x,
            "increasing atr_mult param from 2.0 to 4.0 must widen upper band ({upper_4x} vs {upper_2x})"
        );
    }

    #[test]
    fn wasm_scene_api_emits_boxes_lines_polylines_labels_tables_and_bar_colors() {
        let src = r#"
// @pane: price
// @input: rows | int | 24 | Rows
pub fn calculate(
    _open: &[f64],
    high: &[f64],
    low: &[f64],
    close: &[f64],
    volume: &[f64],
    out: &mut [f64],
) {
    let n = close.len();
    if n < 10 {
        return;
    }
    let rows = (super::param(0, 24.0).round() as usize).clamp(4, 100);
    let (_vl, _vr) = super::visible_range();
    let mut hi = f64::NEG_INFINITY;
    let mut lo = f64::INFINITY;
    for i in 0..n {
        if high[i] > hi { hi = high[i]; }
        if low[i] < lo { lo = low[i]; }
        out[i] = close[i];
    }
    let step = ((hi - lo) / (rows as f64)).max(1e-6);
    let last = (n - 1) as f64;
    for r in 0..rows {
        let y0 = lo + (r as f64) * step;
        let y1 = y0 + step * 0.85;
        super::draw_box(
            last + 4.0,
            y1,
            last + 18.0,
            y0,
            0,
            super::rgba(0x2962ff, 180),
            0,
        );
    }
    super::draw_line(0.0, hi, last + 20.0, hi, super::rgba(0xf44336, 255), 2, 0, 0);
    super::draw_polyline(&[0.0, last * 0.5, last], &[lo, (lo + hi) * 0.5, hi], super::rgba(0x2962ff, 255), 1, false);
    super::draw_label(last + 20.0, hi, "Profile High", super::rgba(0x1e293b, 220), super::rgba(0xf8fafc, 255), 2);
    super::draw_table_cell(2, 2, 2, 0, 0, "Profile High", super::rgba(0xe2e8f0, 255), super::rgba(0x1e293b, 200), 0);
    super::draw_table_cell(2, 2, 2, 1, 0, &format!("{hi:.2}"), super::rgba(0xe2e8f0, 255), super::rgba(0x1e293b, 200), 2);
    if volume[n - 1] > 0.0 {
        super::set_bar_color(n - 1, super::rgba(0x26a69a, 255));
    }
}
"#;
        let artifact = compile_study_source_to_wasm(src).expect("scene study compiles to wasm");
        let fixture = StudyPreviewFixture::generate(PreviewFixturePreset::RangeBound, 80, 60);
        let res = artifact
            .compiled
            .execute_columnar_full(
                &fixture.bars,
                1,
                &[24.0],
                Some((20, 79)),
                StudySandboxLimits::default(),
            )
            .expect("scene study executes in wasmi");
        assert!(
            !res.scene_bytes.is_empty(),
            "scene study must emit binary scene commands"
        );
        assert!(res.scene_bytes.len() > 24 * 40);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn wasm_multi_exchange_stacked_liquidations_compiles_and_stacks_cleanly() {
        let src = r#"
// @pane: separate
// @format: usd
// @require: liquidations
// @input: min_usd | float | 0.0 | Minimum Bar Filter ($) | min=0.0 | step=1000.0 | group=Filters
// @input: unit_mode | choice | USD | Display Unit | options=USD,Contracts | group=Display
// @input: polarity | choice | Shorts Above | Polarity | options=Shorts Above,Longs Above | group=Display
// @output: v1_pos | Venue 1 (+) | histogram | #2563FF
// @output: v2_pos | Venue 2 (+) | histogram | #D946EF
// @output: v3_pos | Venue 3 (+) | histogram | #14C8D8
// @output: v1_neg | Venue 1 (-) | histogram | #1D4ED8
// @output: v2_neg | Venue 2 (-) | histogram | #7E22CE
// @output: v3_neg | Venue 3 (-) | histogram | #0E7C86
// @output: zero | Zero | line | #94A3B838

pub fn calculate_multi(
    _open: &[f64],
    _high: &[f64],
    _low: &[f64],
    close: &[f64],
    _volume: &[f64],
    out: &mut [&mut [f64]],
) {
    let n = close.len();
    if out.len() < 7 || n == 0 {
        return;
    }
    let min_filter = super::param(0, 0.0).max(0.0);
    let use_contracts = super::param_str(1, "USD").eq_ignore_ascii_case("Contracts");
    let longs_above = super::param_str(2, "Shorts Above").eq_ignore_ascii_case("Longs Above");
    let v_count = super::liq::venue_count();

    for i in 0..n {
        out[6][i] = 0.0;
        let read_pair = |slot: usize| -> (f64, f64) {
            if slot >= v_count {
                return (0.0, 0.0);
            }
            let (l, s) = if use_contracts {
                (
                    super::liq::venue_long_contracts(slot, i),
                    super::liq::venue_short_contracts(slot, i),
                )
            } else {
                (
                    super::liq::venue_long_usd(slot, i),
                    super::liq::venue_short_usd(slot, i),
                )
            };
            if longs_above { (l, s) } else { (s, l) }
        };

        let (mut p0, mut n0) = read_pair(0);
        let (p1, n1) = read_pair(1);
        let (p2, n2) = read_pair(2);
        for extra in 3..v_count {
            let (ep, en) = read_pair(extra);
            p0 += ep;
            n0 += en;
        }

        let total_pos = p0 + p1 + p2;
        let total_neg = n0 + n1 + n2;

        if total_pos >= min_filter && total_pos > 0.0 {
            out[0][i] = if p0 > 0.0 { p2 + p1 + p0 } else { f64::NAN };
            out[1][i] = if p1 > 0.0 { p2 + p1 } else { f64::NAN };
            out[2][i] = if p2 > 0.0 { p2 } else { f64::NAN };
        } else {
            out[0][i] = f64::NAN;
            out[1][i] = f64::NAN;
            out[2][i] = f64::NAN;
        }

        if total_neg >= min_filter && total_neg > 0.0 {
            out[3][i] = if n0 > 0.0 { -(n2 + n1 + n0) } else { f64::NAN };
            out[4][i] = if n1 > 0.0 { -(n2 + n1) } else { f64::NAN };
            out[5][i] = if n2 > 0.0 { -n2 } else { f64::NAN };
        } else {
            out[3][i] = f64::NAN;
            out[4][i] = f64::NAN;
            out[5][i] = f64::NAN;
        }
    }
}
"#;
        let spec = parse_study_source_spec(src, "Stacked Liquidations");
        assert_eq!(spec.pane, StudyPaneTarget::Dedicated { group: 0 });
        assert_eq!(
            spec.value_format,
            aeris_chart_integration::ChartStudyValueFormat::UsdCompact
        );
        assert!(spec.capabilities.has(StudyCapabilities::LIQUIDATIONS));
        assert_eq!(spec.outputs.len(), 7);

        let artifact = compile_study_source_to_wasm(src).expect("liquidations study compiles");
        let fixture = StudyPreviewFixture::generate(PreviewFixturePreset::RangeBound, 4, 60);
        let liq = vec![
            aeris_study_sdk::wasm_runtime::WasmVenueLiquidationColumns {
                venue_id: "v_top".to_string(),
                long_usd: vec![1_000_000.0, 2_000_000.0, 0.0, 0.0],
                short_usd: vec![3_000_000.0, 0.0, 5_000_000.0, 0.0],
                long_contracts: vec![10.0; 4],
                short_contracts: vec![20.0; 4],
            },
            aeris_study_sdk::wasm_runtime::WasmVenueLiquidationColumns {
                venue_id: "v_mid".to_string(),
                long_usd: vec![500_000.0, 0.0, 400_000.0, 0.0],
                short_usd: vec![1_500_000.0, 800_000.0, 0.0, 0.0],
                long_contracts: vec![5.0; 4],
                short_contracts: vec![8.0; 4],
            },
            aeris_study_sdk::wasm_runtime::WasmVenueLiquidationColumns {
                venue_id: "v_base".to_string(),
                long_usd: vec![250_000.0, 100_000.0, 0.0, 0.0],
                short_usd: vec![500_000.0, 200_000.0, 1_000_000.0, 0.0],
                long_contracts: vec![2.5; 4],
                short_contracts: vec![5.0; 4],
            },
        ];
        let meta = aeris_study_sdk::wasm_runtime::WasmStudyMeta {
            timeframe_seconds: 60,
            price_scale: 2,
            quantity_scale: 4,
            is_realtime: false,
            is_confirmed_bar: true,
            is_new_bar: false,
            symbol: "BTC".to_string(),
            ..Default::default()
        };
        let res = artifact
            .compiled
            .execute_columnar_extended_with_liquidations(
                &fixture.bars,
                7,
                &[],
                &[],
                &[],
                None,
                &liq,
                None,
                &meta,
                StudySandboxLimits::default(),
            )
            .expect("stacked liquidations executes in wasmi");

        // Bar 0: all 3 venues active above & below 0 -> cumulative stack [5.0M, 2.0M, 0.5M] and [-1.75M, -0.75M, -0.25M]
        assert_eq!(res.outputs[0][0], Some(5_000_000.0));
        assert_eq!(res.outputs[1][0], Some(2_000_000.0));
        assert_eq!(res.outputs[2][0], Some(500_000.0));
        assert_eq!(res.outputs[3][0], Some(-1_750_000.0));
        assert_eq!(res.outputs[4][0], Some(-750_000.0));
        assert_eq!(res.outputs[5][0], Some(-250_000.0));
        assert_eq!(res.outputs[6][0], Some(0.0));

        // Bar 1: v_top short == 0 -> out[0][1] must be None (no phantom cap), while out[1][1] = 1.0M, out[2][1] = 0.2M
        assert_eq!(res.outputs[0][1], None);
        assert_eq!(res.outputs[1][1], Some(1_000_000.0));
        assert_eq!(res.outputs[2][1], Some(200_000.0));

        // Bar 2: v_mid short == 0 while v_top = 5M & v_base = 1M -> out[0][2] = 6M, out[1][2] = None, out[2][2] = 1M
        assert_eq!(res.outputs[0][2], Some(6_000_000.0));
        assert_eq!(res.outputs[1][2], None);
        assert_eq!(res.outputs[2][2], Some(1_000_000.0));

        // Bar 3: zero liquidations -> all 6 histogram outputs None, zero baseline stays 0.0
        for output in res.outputs.iter().take(6) {
            assert_eq!(output[3], None);
        }
        assert_eq!(res.outputs[6][3], Some(0.0));
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn wasm_chart_pattern_scanner_compiles_and_emits_main_chart_scene() {
        let src = r#"
// @pane: price
// @input: pivot_len | int | 5 | Swing Pivot Length | min=2 | max=20 | group=Detection
// @input: max_patterns | int | 6 | Max Recent Patterns | min=1 | max=16 | group=Detection
// @input: pole_atr | float | 1.8 | Min Flagpole (ATR x) | min=0.8 | max=6.0 | step=0.2 | group=Detection
// @input: show_flags | bool | true | Flags & Pennants | group=Patterns
// @input: show_wedges | bool | true | Wedges & Triangles | group=Patterns
// @input: show_reversals | bool | true | H&S & Double Top/Bot | group=Patterns
// @input: show_channels | bool | true | Parallel Channels | group=Patterns
// @input: show_targets | bool | true | Measured Targets | group=Display
// @input: show_zigzag | bool | false | Show Swing ZigZag | group=Display
// @input: show_table | bool | true | Show Scanner Table | group=Display
// @output: bull_upper | Bullish Upper | line | #10B981CC
// @output: bull_lower | Bullish Lower | line | #10B981CC
// @output: bear_upper | Bearish Upper | line | #F43F5ECC
// @output: bear_lower | Bearish Lower | line | #F43F5ECC
// @output: neut_upper | Neutral Upper | line | #3B82F6CC
// @output: neut_lower | Neutral Lower | line | #3B82F6CC
// @output: zigzag | Swing ZigZag | line | #94A3B855
// @fill: 0, 1 | #10B98122
// @fill: 2, 3 | #F43F5E22
// @fill: 4, 5 | #3B82F61E

#[derive(Clone, Copy)]
struct Swing {
    idx: usize,
    price: f64,
    is_high: bool,
}

#[derive(Clone, Copy)]
struct DetectedPattern {
    name: &'static str,
    bias: i8, // 1 = Bullish, -1 = Bearish, 0 = Neutral
    priority: u8,
    start_idx: usize,
    end_idx: usize,
    u_x1: usize,
    u_y1: f64,
    u_x2: usize,
    u_y2: f64,
    l_x1: usize,
    l_y1: f64,
    l_x2: usize,
    l_y2: f64,
    pole_x: Option<usize>,
    pole_y: f64,
    height: f64,
}

fn line_at(x1: usize, y1: f64, x2: usize, y2: f64, x: f64) -> f64 {
    if x2 == x1 {
        return y2;
    }
    let slope = (y2 - y1) / ((x2 as f64) - (x1 as f64));
    y1 + slope * (x - (x1 as f64))
}

pub fn calculate_multi(
    _open: &[f64],
    high: &[f64],
    low: &[f64],
    close: &[f64],
    _volume: &[f64],
    out: &mut [&mut [f64]],
) {
    let n = close.len();
    if out.len() < 7 || n < 20 {
        return;
    }
    for s in out.iter_mut() {
        s.fill(f64::NAN);
    }

    let pivot_len = (super::param_int(0, 5) as usize).clamp(2, 20);
    let max_patterns = (super::param_int(1, 6) as usize).clamp(1, 16);
    let pole_atr = super::param(2, 1.8).clamp(0.8, 6.0);
    let show_flags = super::param_bool(3, true);
    let show_wedges = super::param_bool(4, true);
    let show_reversals = super::param_bool(5, true);
    let show_channels = super::param_bool(6, true);
    let show_targets = super::param_bool(7, true);
    let show_zigzag = super::param_bool(8, false);
    let show_table = super::param_bool(9, true);

    let atr_raw = super::ta::atr(high, low, close, 14);
    let atr_at = |idx: usize| -> f64 {
        let v = atr_raw[idx];
        if v.is_finite() && v > 0.0 {
            v
        } else {
            (close[idx].abs() * 0.008).max(1e-6)
        }
    };

    // 1. Build strictly alternating ZigZag swings
    let mut swings: Vec<Swing> = Vec::with_capacity(128);
    for i in (pivot_len * 2)..n {
        let ph = super::ta::pivothigh(high, i, pivot_len, pivot_len);
        let pl = super::ta::pivotlow(low, i, pivot_len, pivot_len);
        let p_idx = i - pivot_len;

        if let Some(hp) = ph {
            if let Some(last) = swings.last_mut() {
                if last.is_high {
                    if hp >= last.price {
                        *last = Swing { idx: p_idx, price: hp, is_high: true };
                    }
                } else if hp - last.price >= 0.25 * atr_at(p_idx) {
                    swings.push(Swing { idx: p_idx, price: hp, is_high: true });
                }
            } else {
                swings.push(Swing { idx: p_idx, price: hp, is_high: true });
            }
        }
        if let Some(lp) = pl {
            if let Some(last) = swings.last_mut() {
                if !last.is_high {
                    if lp <= last.price {
                        *last = Swing { idx: p_idx, price: lp, is_high: false };
                    }
                } else if last.price - lp >= 0.25 * atr_at(p_idx) {
                    swings.push(Swing { idx: p_idx, price: lp, is_high: false });
                }
            } else {
                swings.push(Swing { idx: p_idx, price: lp, is_high: false });
            }
        }
    }

    if show_zigzag && swings.len() >= 2 {
        for w in swings.windows(2) {
            let a = w[0];
            let b = w[1];
            let span = b.idx.saturating_sub(a.idx).max(1);
            for k in a.idx..=b.idx {
                let t = ((k - a.idx) as f64) / (span as f64);
                out[6][k] = a.price + (b.price - a.price) * t;
            }
        }
    }

    // 2. Scan structural patterns across alternating swings
    let mut candidates: Vec<DetectedPattern> = Vec::new();
    let sc = swings.len();

    // 2A. 5-swing Head & Shoulders / Inverse Head & Shoulders
    if show_reversals && sc >= 5 {
        for m in 4..sc {
            let s0 = swings[m - 4];
            let s1 = swings[m - 3];
            let s2 = swings[m - 2];
            let s3 = swings[m - 1];
            let s4 = swings[m];
            let span = s4.idx.saturating_sub(s0.idx);
            if !(8..=120).contains(&span) {
                continue;
            }
            let atr = atr_at(s2.idx);
            if s0.is_high && !s1.is_high && s2.is_high && !s3.is_high && s4.is_high {
                // Bearish Head & Shoulders: s0=LS, s2=HEAD, s4=RS, Neckline=(s1, s3)
                let head_prom = s2.price - s0.price.max(s4.price);
                let sh_diff = (s0.price - s4.price).abs();
                if head_prom >= 0.35 * atr && sh_diff <= 1.25 * atr {
                    let neck_mid = 0.5 * (s1.price + s3.price);
                    let h = (s2.price - neck_mid).max(atr);
                    candidates.push(DetectedPattern {
                        name: "HEAD & SHOULDERS",
                        bias: -1,
                        priority: 5,
                        start_idx: s0.idx,
                        end_idx: s4.idx,
                        u_x1: s0.idx,
                        u_y1: s0.price,
                        u_x2: s4.idx,
                        u_y2: s4.price,
                        l_x1: s1.idx,
                        l_y1: s1.price,
                        l_x2: s3.idx,
                        l_y2: s3.price,
                        pole_x: Some(s2.idx),
                        pole_y: s2.price,
                        height: h,
                    });
                }
            } else if !s0.is_high && s1.is_high && !s2.is_high && s3.is_high && !s4.is_high {
                // Inverse Head & Shoulders: s0=LS, s2=HEAD, s4=RS, Neckline=(s1, s3)
                let head_prom = s0.price.min(s4.price) - s2.price;
                let sh_diff = (s0.price - s4.price).abs();
                if head_prom >= 0.35 * atr && sh_diff <= 1.25 * atr {
                    let neck_mid = 0.5 * (s1.price + s3.price);
                    let h = (neck_mid - s2.price).max(atr);
                    candidates.push(DetectedPattern {
                        name: "INV H&S",
                        bias: 1,
                        priority: 5,
                        start_idx: s0.idx,
                        end_idx: s4.idx,
                        u_x1: s1.idx,
                        u_y1: s1.price,
                        u_x2: s3.idx,
                        u_y2: s3.price,
                        l_x1: s0.idx,
                        l_y1: s0.price,
                        l_x2: s4.idx,
                        l_y2: s4.price,
                        pole_x: Some(s2.idx),
                        pole_y: s2.price,
                        height: h,
                    });
                }
            }
        }
    }

    // 2B. 3-swing Double Top & Double Bottom
    if show_reversals && sc >= 3 {
        for m in 2..sc {
            let s0 = swings[m - 2];
            let s1 = swings[m - 1];
            let s2 = swings[m];
            let span = s2.idx.saturating_sub(s0.idx);
            if !(6..=80).contains(&span) {
                continue;
            }
            let atr = atr_at(s2.idx);
            if s0.is_high && !s1.is_high && s2.is_high {
                let top_diff = (s2.price - s0.price).abs();
                let depth = s0.price.min(s2.price) - s1.price;
                if top_diff <= 0.42 * atr && depth >= 1.15 * atr {
                    candidates.push(DetectedPattern {
                        name: "DOUBLE TOP",
                        bias: -1,
                        priority: 3,
                        start_idx: s0.idx,
                        end_idx: s2.idx,
                        u_x1: s0.idx,
                        u_y1: s0.price,
                        u_x2: s2.idx,
                        u_y2: s2.price,
                        l_x1: s0.idx,
                        l_y1: s1.price,
                        l_x2: s2.idx,
                        l_y2: s1.price,
                        pole_x: None,
                        pole_y: 0.0,
                        height: depth,
                    });
                }
            } else if !s0.is_high && s1.is_high && !s2.is_high {
                let bot_diff = (s2.price - s0.price).abs();
                let bounce = s1.price - s0.price.max(s2.price);
                if bot_diff <= 0.42 * atr && bounce >= 1.15 * atr {
                    candidates.push(DetectedPattern {
                        name: "DOUBLE BOTTOM",
                        bias: 1,
                        priority: 3,
                        start_idx: s0.idx,
                        end_idx: s2.idx,
                        u_x1: s0.idx,
                        u_y1: s1.price,
                        u_x2: s2.idx,
                        u_y2: s1.price,
                        l_x1: s0.idx,
                        l_y1: s0.price,
                        l_x2: s2.idx,
                        l_y2: s2.price,
                        pole_x: None,
                        pole_y: 0.0,
                        height: bounce,
                    });
                }
            }
        }
    }

    // 2C. 4-swing Flags, Pennants, Wedges, Triangles & Channels
    if sc >= 4 {
        for m in 3..sc {
            let a = swings[m - 3];
            let b = swings[m - 2];
            let c = swings[m - 1];
            let d = swings[m];
            let span = d.idx.saturating_sub(a.idx);
            if !(5..=95).contains(&span) {
                continue;
            }
            let atr = atr_at(d.idx);
            let (h1, h2, l1, l2) = if a.is_high {
                (a, c, b, d)
            } else {
                (b, d, a, c)
            };
            if h2.idx <= h1.idx || l2.idx <= l1.idx {
                continue;
            }
            let u_diff = h2.price - h1.price;
            let l_diff = l2.price - l1.price;
            let width_start = (h1.price - l1.price).abs();
            let width_end = (h2.price - l2.price).abs();
            if width_start < 0.5 * atr {
                continue;
            }

            // Check Bull Flag / Bull Pennant (when `a` is High after an impulsive rally)
            let mut matched_flag = false;
            if show_flags && a.is_high && span <= 45 {
                let lookback = a.idx.saturating_sub(18);
                let mut p_idx = lookback;
                let mut p_low = low[lookback];
                for k in lookback..a.idx {
                    if low[k] < p_low {
                        p_low = low[k];
                        p_idx = k;
                    }
                }
                let pole_h = a.price - p_low;
                let min_flag_low = l1.price.min(l2.price);
                let retrace = a.price - min_flag_low;
                if a.idx > p_idx + 1
                    && pole_h >= pole_atr * atr
                    && retrace <= 0.62 * pole_h
                    && h2.price <= h1.price + 0.15 * atr
                {
                    if l_diff <= 0.12 * atr && l2.price <= l1.price + 0.12 * atr {
                        candidates.push(DetectedPattern {
                            name: "BULL FLAG",
                            bias: 1,
                            priority: 6,
                            start_idx: a.idx,
                            end_idx: d.idx,
                            u_x1: h1.idx,
                            u_y1: h1.price,
                            u_x2: h2.idx,
                            u_y2: h2.price,
                            l_x1: l1.idx,
                            l_y1: l1.price,
                            l_x2: l2.idx,
                            l_y2: l2.price,
                            pole_x: Some(p_idx),
                            pole_y: p_low,
                            height: pole_h,
                        });
                        matched_flag = true;
                    } else if l_diff > 0.12 * atr && width_end < width_start * 0.85 {
                        candidates.push(DetectedPattern {
                            name: "BULL PENNANT",
                            bias: 1,
                            priority: 6,
                            start_idx: a.idx,
                            end_idx: d.idx,
                            u_x1: h1.idx,
                            u_y1: h1.price,
                            u_x2: h2.idx,
                            u_y2: h2.price,
                            l_x1: l1.idx,
                            l_y1: l1.price,
                            l_x2: l2.idx,
                            l_y2: l2.price,
                            pole_x: Some(p_idx),
                            pole_y: p_low,
                            height: pole_h,
                        });
                        matched_flag = true;
                    }
                }
            }

            // Check Bear Flag / Bear Pennant (when `a` is Low after an impulsive drop)
            if show_flags && !matched_flag && !a.is_high && span <= 45 {
                let lookback = a.idx.saturating_sub(18);
                let mut p_idx = lookback;
                let mut p_high = high[lookback];
                for k in lookback..a.idx {
                    if high[k] > p_high {
                        p_high = high[k];
                        p_idx = k;
                    }
                }
                let pole_h = p_high - a.price;
                let max_flag_high = h1.price.max(h2.price);
                let retrace = max_flag_high - a.price;
                if a.idx > p_idx + 1
                    && pole_h >= pole_atr * atr
                    && retrace <= 0.62 * pole_h
                    && l2.price >= l1.price - 0.15 * atr
                {
                    if u_diff >= -0.12 * atr && h2.price >= h1.price - 0.12 * atr {
                        candidates.push(DetectedPattern {
                            name: "BEAR FLAG",
                            bias: -1,
                            priority: 6,
                            start_idx: a.idx,
                            end_idx: d.idx,
                            u_x1: h1.idx,
                            u_y1: h1.price,
                            u_x2: h2.idx,
                            u_y2: h2.price,
                            l_x1: l1.idx,
                            l_y1: l1.price,
                            l_x2: l2.idx,
                            l_y2: l2.price,
                            pole_x: Some(p_idx),
                            pole_y: p_high,
                            height: pole_h,
                        });
                        matched_flag = true;
                    } else if u_diff < -0.12 * atr && width_end < width_start * 0.85 {
                        candidates.push(DetectedPattern {
                            name: "BEAR PENNANT",
                            bias: -1,
                            priority: 6,
                            start_idx: a.idx,
                            end_idx: d.idx,
                            u_x1: h1.idx,
                            u_y1: h1.price,
                            u_x2: h2.idx,
                            u_y2: h2.price,
                            l_x1: l1.idx,
                            l_y1: l1.price,
                            l_x2: l2.idx,
                            l_y2: l2.price,
                            pole_x: Some(p_idx),
                            pole_y: p_high,
                            height: pole_h,
                        });
                        matched_flag = true;
                    }
                }
            }

            if matched_flag {
                continue;
            }

            let flat_tol = 0.35 * atr;
            let converging = width_end < width_start * 0.88;
            let u_slope = u_diff / ((h2.idx - h1.idx) as f64);
            let l_slope = l_diff / ((l2.idx - l1.idx) as f64);
            let parallel = ((u_slope - l_slope) * (span as f64)).abs() <= 0.65 * atr;

            if show_wedges && converging {
                if u_diff.abs() <= flat_tol && l_diff > flat_tol {
                    candidates.push(DetectedPattern {
                        name: "ASC TRIANGLE",
                        bias: 1,
                        priority: 4,
                        start_idx: a.idx,
                        end_idx: d.idx,
                        u_x1: h1.idx,
                        u_y1: h1.price,
                        u_x2: h2.idx,
                        u_y2: h2.price,
                        l_x1: l1.idx,
                        l_y1: l1.price,
                        l_x2: l2.idx,
                        l_y2: l2.price,
                        pole_x: None,
                        pole_y: 0.0,
                        height: width_start,
                    });
                } else if u_diff < -flat_tol && l_diff.abs() <= flat_tol {
                    candidates.push(DetectedPattern {
                        name: "DESC TRIANGLE",
                        bias: -1,
                        priority: 4,
                        start_idx: a.idx,
                        end_idx: d.idx,
                        u_x1: h1.idx,
                        u_y1: h1.price,
                        u_x2: h2.idx,
                        u_y2: h2.price,
                        l_x1: l1.idx,
                        l_y1: l1.price,
                        l_x2: l2.idx,
                        l_y2: l2.price,
                        pole_x: None,
                        pole_y: 0.0,
                        height: width_start,
                    });
                } else if u_diff < -flat_tol && l_diff < -0.15 * atr {
                    candidates.push(DetectedPattern {
                        name: "FALLING WEDGE",
                        bias: 1,
                        priority: 4,
                        start_idx: a.idx,
                        end_idx: d.idx,
                        u_x1: h1.idx,
                        u_y1: h1.price,
                        u_x2: h2.idx,
                        u_y2: h2.price,
                        l_x1: l1.idx,
                        l_y1: l1.price,
                        l_x2: l2.idx,
                        l_y2: l2.price,
                        pole_x: None,
                        pole_y: 0.0,
                        height: width_start,
                    });
                } else if u_diff > 0.15 * atr && l_diff > flat_tol {
                    candidates.push(DetectedPattern {
                        name: "RISING WEDGE",
                        bias: -1,
                        priority: 4,
                        start_idx: a.idx,
                        end_idx: d.idx,
                        u_x1: h1.idx,
                        u_y1: h1.price,
                        u_x2: h2.idx,
                        u_y2: h2.price,
                        l_x1: l1.idx,
                        l_y1: l1.price,
                        l_x2: l2.idx,
                        l_y2: l2.price,
                        pole_x: None,
                        pole_y: 0.0,
                        height: width_start,
                    });
                } else if u_diff < -flat_tol && l_diff > flat_tol {
                    candidates.push(DetectedPattern {
                        name: "SYM TRIANGLE",
                        bias: 0,
                        priority: 3,
                        start_idx: a.idx,
                        end_idx: d.idx,
                        u_x1: h1.idx,
                        u_y1: h1.price,
                        u_x2: h2.idx,
                        u_y2: h2.price,
                        l_x1: l1.idx,
                        l_y1: l1.price,
                        l_x2: l2.idx,
                        l_y2: l2.price,
                        pole_x: None,
                        pole_y: 0.0,
                        height: width_start,
                    });
                }
            } else if show_channels && parallel {
                let (cname, cbias) = if u_diff > flat_tol {
                    ("CHANNEL UP", 1)
                } else if u_diff < -flat_tol {
                    ("CHANNEL DOWN", -1)
                } else {
                    ("RANGE BOX", 0)
                };
                candidates.push(DetectedPattern {
                    name: cname,
                    bias: cbias,
                    priority: 2,
                    start_idx: a.idx,
                    end_idx: d.idx,
                    u_x1: h1.idx,
                    u_y1: h1.price,
                    u_x2: h2.idx,
                    u_y2: h2.price,
                    l_x1: l1.idx,
                    l_y1: l1.price,
                    l_x2: l2.idx,
                    l_y2: l2.price,
                    pole_x: None,
                    pole_y: 0.0,
                    height: width_start,
                });
            }
        }
    }

    // 3. Select up to `max_patterns` non-overlapping newest patterns (preferring higher priority on overlap)
    candidates.sort_by(|a, b| b.end_idx.cmp(&a.end_idx).then_with(|| b.priority.cmp(&a.priority)));
    let mut selected: Vec<DetectedPattern> = Vec::new();
    for cand in candidates {
        let overlaps = selected.iter().any(|existing| {
            cand.start_idx <= existing.end_idx && existing.start_idx <= cand.end_idx
        });
        if !overlaps {
            selected.push(cand);
            if selected.len() >= max_patterns {
                break;
            }
        }
    }
    selected.sort_by_key(|p| p.start_idx);

    let bull_stroke = super::rgba(0x10B981, 240);
    let bull_badge = super::rgba(0x065F46, 235);
    let bull_target_fill = super::rgba(0x10B981, 30);
    let bear_stroke = super::rgba(0xF43F5E, 240);
    let bear_badge = super::rgba(0x881337, 235);
    let bear_target_fill = super::rgba(0xF43F5E, 30);
    let neut_stroke = super::rgba(0x3B82F6, 235);
    let neut_badge = super::rgba(0x1E3A8A, 235);
    let pole_col = super::rgba(0xF59E0B, 245);
    let white_txt = super::rgba(0xF8FAFC, 255);

    let mut summary_rows: Vec<(&'static str, &'static str, &'static str, f64)> = Vec::new();

    for pat in &selected {
        let proj_end = (pat.end_idx + 12).min(n - 1);

        // Check post-pattern breakout / breakdown
        let mut broke_dir: i8 = 0;
        let mut broke_idx: usize = pat.end_idx;
        let mut broke_price: f64 = close[pat.end_idx];
        for k in (pat.end_idx + 1)..=proj_end {
            let up_lvl = line_at(pat.u_x1, pat.u_y1, pat.u_x2, pat.u_y2, k as f64);
            let lo_lvl = line_at(pat.l_x1, pat.l_y1, pat.l_x2, pat.l_y2, k as f64);
            if pat.bias >= 0 && close[k] > up_lvl {
                broke_dir = 1;
                broke_idx = k;
                broke_price = close[k];
                break;
            }
            if pat.bias <= 0 && close[k] < lo_lvl {
                broke_dir = -1;
                broke_idx = k;
                broke_price = close[k];
                break;
            }
        }

        let effective_bias = if broke_dir != 0 { broke_dir } else { pat.bias };
        let (stroke, badge_bg, fill_pair) = if effective_bias > 0 {
            (bull_stroke, bull_badge, 0usize)
        } else if effective_bias < 0 {
            (bear_stroke, bear_badge, 2usize)
        } else {
            (neut_stroke, neut_badge, 4usize)
        };

        let draw_to = if broke_dir != 0 { broke_idx } else { proj_end };

        // Populate diagonal BandFill between upper & lower pattern trendlines
        for k in pat.start_idx..=draw_to {
            let u = line_at(pat.u_x1, pat.u_y1, pat.u_x2, pat.u_y2, k as f64);
            let l = line_at(pat.l_x1, pat.l_y1, pat.l_x2, pat.l_y2, k as f64);
            if u >= l {
                out[fill_pair][k] = u;
                out[fill_pair + 1][k] = l;
            }
        }

        // Draw crisp structural boundary trendlines
        let x1 = pat.start_idx as f64;
        let x2 = (draw_to as f64) + if draw_to == n - 1 { 6.0 } else { 0.0 };
        super::draw_line(
            x1,
            line_at(pat.u_x1, pat.u_y1, pat.u_x2, pat.u_y2, x1),
            x2,
            line_at(pat.u_x1, pat.u_y1, pat.u_x2, pat.u_y2, x2),
            stroke,
            2,
            super::LINE_SOLID,
            super::EXTEND_NONE,
        );
        super::draw_line(
            x1,
            line_at(pat.l_x1, pat.l_y1, pat.l_x2, pat.l_y2, x1),
            x2,
            line_at(pat.l_x1, pat.l_y1, pat.l_x2, pat.l_y2, x2),
            stroke,
            2,
            super::LINE_SOLID,
            super::EXTEND_NONE,
        );

        // Draw Flagpole (for Flags & Pennants) or Head marker (for H&S / Inv H&S)
        if let Some(px) = pat.pole_x {
            if px < pat.start_idx {
                let anchor_y = if pat.bias > 0 {
                    line_at(pat.u_x1, pat.u_y1, pat.u_x2, pat.u_y2, pat.start_idx as f64)
                } else {
                    line_at(pat.l_x1, pat.l_y1, pat.l_x2, pat.l_y2, pat.start_idx as f64)
                };
                super::draw_line(
                    px as f64,
                    pat.pole_y,
                    pat.start_idx as f64,
                    anchor_y,
                    pole_col,
                    2,
                    super::LINE_DASHED,
                    super::EXTEND_NONE,
                );
            } else {
                // H&S / Inv H&S Head callout
                let head_style = if pat.bias < 0 { super::LABEL_DOWN } else { super::LABEL_UP };
                super::draw_label(px as f64, pat.pole_y, "HEAD", badge_bg, white_txt, head_style);
            }
        }

        // Pattern title pill badge
        let mid_x = ((pat.start_idx + pat.end_idx) as f64) * 0.5;
        if effective_bias >= 0 {
            let top_y = line_at(pat.u_x1, pat.u_y1, pat.u_x2, pat.u_y2, mid_x);
            super::draw_label(mid_x, top_y, pat.name, badge_bg, white_txt, super::LABEL_DOWN);
        } else {
            let bot_y = line_at(pat.l_x1, pat.l_y1, pat.l_x2, pat.l_y2, mid_x);
            super::draw_label(mid_x, bot_y, pat.name, badge_bg, white_txt, super::LABEL_UP);
        }

        // Measured-move target & breakout confirmation
        let ref_x = broke_idx as f64;
        let base_lvl = if effective_bias >= 0 {
            line_at(pat.u_x1, pat.u_y1, pat.u_x2, pat.u_y2, ref_x)
        } else {
            line_at(pat.l_x1, pat.l_y1, pat.l_x2, pat.l_y2, ref_x)
        };
        let target_price = if effective_bias >= 0 {
            base_lvl + pat.height
        } else {
            base_lvl - pat.height
        };

        if broke_dir != 0 {
            let (b_txt, b_style) = if broke_dir > 0 {
                ("BREAKOUT ▲", super::LABEL_UP)
            } else {
                ("BREAKDOWN ▼", super::LABEL_DOWN)
            };
            super::draw_label(
                broke_idx as f64,
                broke_price,
                b_txt,
                badge_bg,
                white_txt,
                b_style,
            );
            if show_targets {
                let tx2 = ((broke_idx + 10).min(n + 6)) as f64;
                let t_fill = if broke_dir > 0 { bull_target_fill } else { bear_target_fill };
                super::draw_box(broke_idx as f64, target_price, tx2, base_lvl, stroke, t_fill, 1);
                super::draw_line(
                    broke_idx as f64,
                    target_price,
                    tx2,
                    target_price,
                    stroke,
                    1,
                    super::LINE_DASHED,
                    super::EXTEND_NONE,
                );
            }
            if broke_idx + 1 == n {
                super::emit_alert(
                    broke_idx,
                    "pattern_breakout",
                    &format!("{} confirmed ({:.2})", pat.name, broke_price),
                    super::ALERT_ONCE_PER_BAR_CLOSE,
                );
            }
        } else if show_targets && pat.end_idx + 15 >= n {
            // Project live measured-move target ray on active forming pattern
            let tx1 = pat.end_idx as f64;
            let tx2 = (n + 6) as f64;
            super::draw_line(
                tx1,
                target_price,
                tx2,
                target_price,
                stroke,
                1,
                super::LINE_DOTTED,
                super::EXTEND_NONE,
            );
        }

        let bias_lbl = if effective_bias > 0 {
            "BULL"
        } else if effective_bias < 0 {
            "BEAR"
        } else {
            "WAIT"
        };
        let status_lbl = if broke_dir > 0 {
            "BROKE ▲"
        } else if broke_dir < 0 {
            "BROKE ▼"
        } else {
            "FORMING"
        };
        summary_rows.push((pat.name, bias_lbl, status_lbl, target_price));
    }

    // 4. Optional sleek Top-Right Scanner HUD
    if show_table {
        let hdr_bg = super::rgba(0x0F172A, 230);
        let row_bg = super::rgba(0x1E293B, 210);
        let muted_txt = super::rgba(0x94A3B8, 255);
        let max_rows = summary_rows.len().min(5);
        let total_rows = (max_rows + 1).max(2) as u16;
        super::draw_table_cell(2, 4, total_rows, 0, 0, "PATTERN", muted_txt, hdr_bg, 0);
        super::draw_table_cell(2, 4, total_rows, 1, 0, "BIAS", muted_txt, hdr_bg, 1);
        super::draw_table_cell(2, 4, total_rows, 2, 0, "STATE", muted_txt, hdr_bg, 1);
        super::draw_table_cell(2, 4, total_rows, 3, 0, "TARGET", muted_txt, hdr_bg, 2);

        if summary_rows.is_empty() {
            super::draw_table_cell(2, 4, total_rows, 0, 1, "Scanning...", muted_txt, row_bg, 0);
            super::draw_table_cell(2, 4, total_rows, 1, 1, "—", muted_txt, row_bg, 1);
            super::draw_table_cell(2, 4, total_rows, 2, 1, "—", muted_txt, row_bg, 1);
            super::draw_table_cell(2, 4, total_rows, 3, 1, "—", muted_txt, row_bg, 2);
        } else {
            let prec = usize::from(super::syminfo::price_scale().min(6));
            for (idx, &(pname, pbias, pstate, ptgt)) in summary_rows.iter().rev().take(5).enumerate() {
                let r = (idx + 1) as u16;
                let b_col = if pbias == "BULL" {
                    super::rgba(0x34D399, 255)
                } else if pbias == "BEAR" {
                    super::rgba(0xFB7185, 255)
                } else {
                    super::rgba(0x60A5FA, 255)
                };
                super::draw_table_cell(2, 4, total_rows, 0, r, pname, white_txt, row_bg, 0);
                super::draw_table_cell(2, 4, total_rows, 1, r, pbias, b_col, row_bg, 1);
                super::draw_table_cell(2, 4, total_rows, 2, r, pstate, white_txt, row_bg, 1);
                super::draw_table_cell(
                    2,
                    4,
                    total_rows,
                    3,
                    r,
                    &format!("{ptgt:.prec$}"),
                    b_col,
                    row_bg,
                    2,
                );
            }
        }
    }
}
"#;
        let spec = parse_study_source_spec(src, "Chart Pattern Scanner");
        assert_eq!(spec.pane, StudyPaneTarget::Price);
        assert_eq!(spec.outputs.len(), 7);
        assert_eq!(spec.fills.len(), 3);

        let artifact = compile_study_source_to_wasm(src).expect("pattern scanner compiles to wasm");
        for preset in [
            PreviewFixturePreset::Uptrend,
            PreviewFixturePreset::VolatilitySpike,
            PreviewFixturePreset::RangeBound,
        ] {
            let fixture = StudyPreviewFixture::generate(preset, 240, 60);
            let res = artifact
                .compiled
                .execute_columnar_outputs(&fixture.bars, 7, StudySandboxLimits::default())
                .expect("pattern scanner executes cleanly in wasmi");
            assert!(
                res.scene_object_count > 0,
                "pattern scanner must emit scene objects on {preset:?}"
            );
            assert!(
                res.scene_object_count < 400,
                "scene object count {} must stay well inside 1200 ceiling",
                res.scene_object_count
            );
        }
    }

    #[test]
    fn pine_v2_run_entrypoint_compiles_and_syncs_manifest() {
        let src = r#"//@version=2
// @output: st | Supertrend | line | #22C55E
indicator!(title = "Pine Supertrend", shorttitle = "PST", overlay = true, calc_mode = "bar_close");

pub fn run(ctx: &mut super::Ctx<'_>) {
    let (st, dir) = super::ta::supertrend(ctx.high, ctx.low, ctx.close, 3.0, 10);
    ctx.plot_series(0, &st);
    let last = ctx.last_bar();
    if last > 10 && dir[last] > 0.0 {
        super::BoxZone::new((last - 2) as f64, ctx.high[last], last as f64, ctx.low[last])
            .fill(super::Color::rgba(34, 197, 94, 40))
            .draw();
    }
    let mut tbl = super::Table::new(super::TABLE_TOP_RIGHT, 1, 1);
    tbl.cell(0, 0, "PST", super::ALIGN_CENTER);
}
"#;
        let spec = parse_study_source_spec(src, "Fallback");
        assert_eq!(spec.script_version, 2);
        assert_eq!(spec.declared_title.as_deref(), Some("Pine Supertrend"));
        assert_eq!(spec.short_title.as_deref(), Some("PST"));
        assert_eq!(spec.pane, StudyPaneTarget::Price);
        assert_eq!(spec.update_cadence, StudyUpdateCadence::OnBarClose);
        assert!(
            spec.inputs
                .iter()
                .any(|i| i.identifier == STUDY_UPDATE_MODE_SETTING_ID)
        );

        let bad_diags =
            validate_study_source_static("//@version=99\npub fn run(_ctx: &mut super::Ctx<'_>) {}");
        assert!(
            bad_diags
                .iter()
                .any(|d| d.code.as_deref() == Some("AERIS_UNSUPPORTED_SCRIPT_VERSION"))
        );

        let dir = std::env::temp_dir().join(format!("aeris_pine_v2_store_{}", std::process::id()));
        drop(fs::remove_dir_all(&dir));
        let store = StudyProjectStore::new(&dir);
        let saved = store
            .save_source_with_manifest_sync("pine_st", "Initial", src)
            .expect("save_source_with_manifest_sync succeeds");
        assert_eq!(saved.manifest.name, "Pine Supertrend");
        assert_eq!(saved.manifest.short_title.as_deref(), Some("PST"));
        assert_eq!(saved.manifest.script_version, 2);
        assert!(!saved.manifest.favorite);

        let fav = store.toggle_favorite("pine_st").expect("toggle_favorite");
        assert!(fav);
        let menu = store.list_menu_scripts();
        assert_eq!(menu.len(), 1);
        assert_eq!(menu[0].identifier, "pine_st");
        assert!(menu[0].favorite);
        drop(fs::remove_dir_all(&dir));

        let artifact = compile_study_source_to_wasm(src).expect("pine v2 run() compiles to wasm");
        let fixture = StudyPreviewFixture::generate(PreviewFixturePreset::Uptrend, 120, 60);
        let res = artifact
            .compiled
            .execute_columnar_outputs(&fixture.bars, 1, StudySandboxLimits::default())
            .expect("pine v2 executes in wasmi");
        assert!(res.outputs[0].iter().flatten().count() > 80);
    }

    #[test]
    fn unicode_comments_and_non_ascii_colors_do_not_panic_directive_parsers() {
        let src = r#"//@version=2
// ══════════════════════════════════════════════════════════
// ▲ HTF SWEEP CISD · ▰▱
// @use: user.math_lib
// @input: bad_col | color | #══ | Bad Non-ASCII Color
indicator!(title = "Unicode Safe", overlay = true);
pub fn run(_ctx: &mut super::Ctx<'_>) {}
"#;
        let libs = parse_library_imports(src);
        assert_eq!(libs, vec!["user.math_lib".to_string()]);
        assert!(parse_hex_study_color("#══").is_none());
        let parsed = parse_study_source_spec(src, "Default");
        assert_eq!(parsed.declared_title.as_deref(), Some("Unicode Safe"));
    }

    #[test]
    fn multi_output_study_keeps_study_title_on_first_output_and_output_names_on_additional_outputs()
    {
        let src = r#"//@version=2
// @output: fast | Fast Line | line | #22c55e
// @output: slow | Slow Line | line | #ef4444
indicator!(title = "Custom Oscillator", shorttitle = "COSC", overlay = false);
pub fn run(_ctx: &mut super::Ctx<'_>) {}
"#;
        let spec = parse_study_source_spec(src, "Fallback");
        assert_eq!(spec.pane, StudyPaneTarget::Dedicated { group: 0 });
        assert_eq!(spec.short_title.as_deref(), Some("COSC"));
        assert_eq!(spec.outputs.len(), 2);

        let study_legend_title = spec
            .short_title
            .as_deref()
            .or(spec.declared_title.as_deref())
            .filter(|t| !t.trim().is_empty());
        let titles: Vec<&str> = spec
            .outputs
            .iter()
            .enumerate()
            .map(|(idx, out)| {
                if idx == 0 {
                    study_legend_title.unwrap_or(&out.title)
                } else if !out.title.trim().is_empty() {
                    out.title.as_str()
                } else {
                    study_legend_title.unwrap_or(&out.title)
                }
            })
            .collect();
        assert_eq!(titles, vec!["COSC", "Slow Line"]);
    }

    #[test]
    fn load_library_preserves_manifest_kind_favorite_revision_and_last_good() {
        let dir =
            std::env::temp_dir().join(format!("aeris_load_lib_preserve_{}", std::process::id()));
        drop(fs::remove_dir_all(&dir));
        let store = StudyProjectStore::new(&dir);
        let mut lib = StudyProjectLibrary::new();
        lib.create_from_template(
            "user.my_lib",
            "My Lib",
            StudyProjectTemplate::StatelessOverlay,
        )
        .expect("create");
        let src = "//@version=2\nlibrary!(title = \"My Math\", shorttitle = \"MM\");\npub fn helper() -> f64 { 1.0 }\n".to_string();
        lib.update_source("user.my_lib", src.clone())
            .expect("update");
        lib.sync_manifest_metadata(
            "user.my_lib",
            Some("My Math".to_string()),
            Some("MM".to_string()),
            2,
            StudyScriptKind::Library,
        )
        .expect("sync");
        let digest = "b".repeat(64);
        lib.record_build_success("user.my_lib", digest.clone(), digest.clone())
            .expect("build success");
        assert_eq!(
            lib.get("user.my_lib")
                .unwrap()
                .manifest
                .implementation_revision,
            2
        );
        store
            .save_project(lib.get("user.my_lib").unwrap())
            .expect("save");
        assert!(store.toggle_favorite("user.my_lib").expect("fav"));

        let (reloaded, warnings) = store.load_library();
        assert_eq!(warnings, Vec::<String>::new());
        let proj = reloaded.get("user.my_lib").expect("reloaded project");
        assert_eq!(proj.manifest.kind, StudyScriptKind::Library);
        assert_eq!(proj.manifest.short_title.as_deref(), Some("MM"));
        assert_eq!(proj.manifest.script_version, 2);
        assert!(proj.manifest.favorite);
        assert_eq!(proj.manifest.implementation_revision, 2);
        assert_eq!(proj.last_good_source.as_deref(), Some(src.as_str()));
        assert!(
            store.list_menu_scripts().is_empty(),
            "libraries excluded from Indicators menu"
        );
        drop(fs::remove_dir_all(&dir));
    }

    #[test]
    fn header_macro_parser_handles_equals_in_title_and_reports_unknown_keys() {
        let ok_src = r#"//@version=2
indicator!("RSI = Momentum // v2", shorttitle = "R=M", overlay = false);
pub fn run(_ctx: &mut super::Ctx<'_>) {}
"#;
        let (spec, diags) = parse_study_source_spec_with_diagnostics(ok_src, "Fallback");
        assert!(diags.is_empty(), "expected no diagnostics, got {diags:?}");
        assert_eq!(spec.declared_title.as_deref(), Some("RSI = Momentum // v2"));
        assert_eq!(spec.short_title.as_deref(), Some("R=M"));
        assert_eq!(spec.pane, StudyPaneTarget::Dedicated { group: 0 });

        let bad_src = r#"//@version=2
indicator!(title = "Bad", bogus_opt = true);
pub fn run(_ctx: &mut super::Ctx<'_>) {}
"#;
        let (_, bad_diags) = parse_study_source_spec_with_diagnostics(bad_src, "Fallback");
        assert!(
            bad_diags
                .iter()
                .any(|d| d.code.as_deref() == Some("AERIS_HEADER_KEY")),
            "expected AERIS_HEADER_KEY diagnostic, got {bad_diags:?}"
        );
    }

    #[test]
    fn edge_anchored_study_scene_primitives_compile_and_execute_end_to_end() {
        let src = r#"//@version=2
indicator!(title = "Edge Clamped Profile", shorttitle = "ECP", overlay = true);

pub fn run(ctx: &mut super::Ctx<'_>) {
    let last = ctx.last_bar();
    let mid = ctx.close()[last];
    super::BoxZone::new(0.0, mid + 2.0, 48.0, mid - 2.0)
        .anchor_right()
        .fill(super::Color::rgba(0, 229, 255, 180))
        .draw();
    super::Polyline::new()
        .anchor_left()
        .point(0.0, mid - 5.0)
        .point(75.0, mid)
        .point(25.0, mid + 5.0)
        .color(super::Color::rgb(255, 255, 255))
        .width(2)
        .draw();
    super::Line::new(0.0, mid, 60.0, mid)
        .anchor_right()
        .extend(super::EXTEND_LEFT)
        .color(super::Color::rgb(250, 204, 21))
        .width(2)
        .draw();
    super::Label::at(6.0, mid, "POC")
        .anchor_right()
        .shape(super::LABEL_TEXT_ONLY)
        .color(super::Color::rgba(0, 0, 0, 0), super::Color::rgb(250, 204, 21))
        .draw();
}
"#;
        let (diags, _summary, telemetry) =
            run_offline_preview_check(src, PreviewFixturePreset::Uptrend);
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let telemetry = telemetry.expect("telemetry present");
        assert_eq!(telemetry.scene_object_count, 4);

        let artifact = compile_study_source_to_wasm(src)
            .expect("edge-anchored v2 script compiles cleanly to wasm");
        let fixture = StudyPreviewFixture::generate(PreviewFixturePreset::Uptrend, 60, 60);
        let res = artifact
            .compiled
            .execute_columnar_outputs(&fixture.bars, 0, StudySandboxLimits::default())
            .expect("edge-anchored v2 script executes in wasmi");
        assert_eq!(res.scene_object_count, 4);
        assert!(
            res.scene_bytes.starts_with(&[30, 2, 18]),
            "first object must emit OP_ANCHOR_PREFIX(RightEdgePx) + OP_BOX_V2"
        );
    }

    #[test]
    fn live_tape_time_and_sales_script_and_input_step_validation_work_end_to_end() {
        // 1. Unaligned default/min/step must be caught immediately by editor diagnostics.
        let bad_input_src = r#"//@version=2
// @input: w | int | 58 | Width | min=20 | max=220 | step=4
indicator!(title = "Bad Step", overlay = true);
pub fn run(_ctx: &mut super::Ctx<'_>) {}
"#;
        let (_, bad_diags) = parse_study_source_spec_with_diagnostics(bad_input_src, "Bad");
        assert!(
            bad_diags
                .iter()
                .any(|d| d.code.as_deref() == Some("AERIS_INPUT_DEFAULT")),
            "expected AERIS_INPUT_DEFAULT diagnostic, got {bad_diags:?}"
        );

        // 2. Time & Sales on Chart v2 script using `super::tape::*` compiles, validates, and renders.
        let tns_src = r#"//@version=2
// @require: trades
// @input: position | choice | Top Right | Position | options=Top Right,Middle Right,Bottom Right,Top Left,Middle Left,Bottom Left | group=Layout
// @input: rows | int | 16 | Rows | min=5 | max=45 | step=1 | group=Layout
// @input: min_size | float | 0.0 | Min Size Filter | min=0.0 | max=100000.0 | step=0.1 | group=Filters
// @input: big_size | float | 5.0 | Large Print Threshold | min=0.1 | max=100000.0 | step=0.1 | group=Filters
// @input: decimals | int | 2 | Price Decimals | min=0 | max=6 | step=1 | group=Display
indicator!(title = "Time & Sales", shorttitle = "T&S", overlay = true);

pub fn run(ctx: &mut super::Ctx<'_>) {
    let pos_name = ctx.str("position", "Top Right");
    let pos = match pos_name.as_str() {
        "Middle Right" => super::TABLE_MIDDLE_RIGHT,
        "Bottom Right" => super::TABLE_BOTTOM_RIGHT,
        "Top Left" => super::TABLE_TOP_LEFT,
        "Middle Left" => super::TABLE_MIDDLE_LEFT,
        "Bottom Left" => super::TABLE_BOTTOM_LEFT,
        _ => super::TABLE_TOP_RIGHT,
    };
    let max_rows = ctx.int("rows", 16).clamp(5, 45) as usize;
    let min_size = ctx.float("min_size", 0.0).max(0.0);
    let big_size = ctx.float("big_size", 5.0).max(0.0);
    let decimals = ctx.int("decimals", 2).clamp(0, 6) as usize;

    let total_prints = super::tape::len();
    let mut shown: Vec<usize> = Vec::with_capacity(max_rows);
    for i in 0..total_prints {
        if super::tape::qty(i) >= min_size {
            shown.push(i);
            if shown.len() >= max_rows {
                break;
            }
        }
    }

    let table_rows = (shown.len().max(1) + 2) as u16;
    let mut tbl = super::Table::new(pos, 3, table_rows);
    tbl.header(0, "TIME");
    tbl.header(1, "PRICE");
    tbl.header(2, "SIZE");

    for (r, &idx) in shown.iter().enumerate() {
        let (h, m, s) = super::tape::time_hms(idx);
        let px = super::tape::price(idx);
        let qty = super::tape::qty(idx);
        let is_buy = super::tape::is_buy(idx);
        let is_big = qty >= big_size;
        let fg = if is_buy {
            super::Color::rgb(34, 197, 94)
        } else {
            super::Color::rgb(248, 113, 113)
        };
        let bg = if is_big {
            if is_buy {
                super::Color::rgba(34, 197, 94, 70)
            } else {
                super::Color::rgba(239, 68, 68, 70)
            }
        } else {
            super::Color::rgba(15, 23, 42, 215)
        };
        let row = (r + 1) as u16;
        let time_txt = format!("{h:02}:{m:02}:{s:02}");
        let px_txt = format!("{px:.decimals$}");
        let qty_txt = format!("{qty:.2}");
        tbl.cell_styled(0, row, &time_txt, super::Color::rgb(148, 163, 184), bg, super::ALIGN_LEFT, super::SIZE_TINY, is_big, 1, 1);
        tbl.cell_styled(1, row, &px_txt, fg, bg, super::ALIGN_RIGHT, super::SIZE_TINY, is_big, 1, 1);
        tbl.cell_styled(2, row, &qty_txt, fg, bg, super::ALIGN_RIGHT, super::SIZE_TINY, is_big, 1, 1);
    }
}
"#;
        let (spec, diags) = parse_study_source_spec_with_diagnostics(tns_src, "T&S");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        assert!(spec.capabilities.has(StudyCapabilities::ORDER_FLOW));
        assert!(StudySettings::defaults(&spec.inputs).is_ok());

        let (preview_diags, _summary, telemetry) =
            run_offline_preview_check(tns_src, PreviewFixturePreset::Uptrend);
        assert!(
            preview_diags.is_empty(),
            "unexpected preview diagnostics: {preview_diags:?}"
        );
        let telemetry = telemetry.expect("telemetry present");
        assert_eq!(telemetry.scene_object_count, 1); // 1 Time & Sales Table HUD
    }

    const LIVE_TAPE_PROFILE_SCRIPT: &str = r#"//@version=2
// @require: trades
// @input: side | choice | Right | Anchor Side | options=Right,Left | group=Layout
// @input: mode | choice | Stacked | Bar Mode | options=Stacked,Delta,Split | group=Layout
// @input: source | choice | Full Tape | Tape Scope | options=Full Tape,Rolling Window | group=Tape
// @input: rows | int | 40 | Price Rows (Visible) | min=10 | max=100 | step=2 | group=Layout
// @input: width_px | int | 140 | Max Bar Width (px) | min=40 | max=360 | step=10 | group=Layout
// @input: offset_px | int | 0 | Edge Offset (px) | min=0 | max=300 | step=5 | group=Layout
// @input: window_secs | int | 60 | Rolling Window (sec) | min=5 | max=600 | step=5 | group=Tape
// @input: min_size | float | 0.0 | Min Print Size (Rolling) | min=0.0 | max=100000.0 | step=0.1 | group=Tape
// @input: show_text | bool | true | Show Size Labels | group=Display
// @input: qty_decimals | int | 2 | Size Decimals | min=0 | max=4 | step=1 | group=Display
// @input: buy_color | color | #22c55ecc | Buy Prints | group=Style
// @input: sell_color | color | #ef4444cc | Sell Prints | group=Style
// @input: last_color | color | #facc15ff | Latest Print Border | group=Style
indicator!(title = "Time & Sales Profile", shorttitle = "T&S Profile", overlay = true);

pub fn run(ctx: &mut super::Ctx<'_>) {
    let n = ctx.len();
    if n == 0 {
        return;
    }

    let side = ctx.str("side", "Right");
    let is_left = side == "Left";
    let anchor = if is_left {
        super::ANCHOR_LEFT
    } else {
        super::ANCHOR_RIGHT
    };
    let mode = ctx.str("mode", "Stacked");
    let source = ctx.str("source", "Full Tape");
    let rows = ctx.int("rows", 40).clamp(10, 100) as f64;
    let width_px = ctx.int("width_px", 140).clamp(40, 360) as f64;
    let offset_px = ctx.int("offset_px", 0).clamp(0, 300) as f64;
    let window_ms = ctx.int("window_secs", 60).clamp(5, 600) * 1_000;
    let min_size = ctx.float("min_size", 0.0).max(0.0);
    let show_text = ctx.bool("show_text", true);
    let qty_dec = ctx.int("qty_decimals", 2).clamp(0, 4) as usize;
    let buy_col = ctx.color("buy_color", super::Color::rgba(34, 197, 94, 204));
    let sell_col = ctx.color("sell_color", super::Color::rgba(239, 68, 68, 204));
    let last_col = ctx.color("last_color", super::Color::rgba(250, 204, 21, 255));
    let text_col = super::Color::rgba(248, 250, 252, 235);
    let transparent = super::Color::rgba(0, 0, 0, 0);

    // Derive bar height from the currently visible chart price range so every row stays readable
    // across all instruments (BTC, NQ, ES, FX, equities) and zoom levels.
    let (vl, vr) = super::visible_range();
    let s = vl.min(n - 1);
    let e = vr.min(n - 1).max(s);
    let (high, low, close) = (ctx.high(), ctx.low(), ctx.close());
    let (mut vis_min, mut vis_max) = (f64::INFINITY, f64::NEG_INFINITY);
    for i in s..=e {
        if low[i].is_finite() {
            vis_min = vis_min.min(low[i]);
        }
        if high[i].is_finite() {
            vis_max = vis_max.max(high[i]);
        }
    }
    if !vis_min.is_finite() || !vis_max.is_finite() || vis_max <= vis_min {
        let last_c = close[n - 1];
        vis_min = last_c * 0.99;
        vis_max = last_c * 1.01;
    }
    let step = ((vis_max - vis_min) / rows).max(super::syminfo::mintick().max(1e-6));
    let pad = step * 0.08;

    let mut buckets: std::collections::BTreeMap<i64, (f64, f64)> =
        std::collections::BTreeMap::new();
    let last_px = if super::tape::len() > 0 {
        super::tape::price(0)
    } else {
        f64::NAN
    };
    let last_bucket = if last_px.is_finite() {
        Some((last_px / step).floor() as i64)
    } else {
        None
    };

    if source == "Rolling Window" {
        let count = super::tape::len();
        if count > 0 {
            let newest_ms = super::tape::time_ms(0);
            let cutoff_ms = newest_ms.saturating_sub(window_ms);
            for i in 0..count {
                let ts = super::tape::time_ms(i);
                if ts < cutoff_ms {
                    break;
                }
                let px = super::tape::price(i);
                let qty = super::tape::qty(i);
                if !px.is_finite() || !qty.is_finite() || qty < min_size || qty <= 0.0 {
                    continue;
                }
                let key = (px / step).floor() as i64;
                let entry = buckets.entry(key).or_insert((0.0, 0.0));
                if super::tape::is_buy(i) {
                    entry.0 += qty;
                } else if super::tape::is_sell(i) {
                    entry.1 += qty;
                } else {
                    entry.0 += qty * 0.5;
                    entry.1 += qty * 0.5;
                }
            }
        }
    } else {
        let levels = super::tape::level_count();
        for i in 0..levels {
            let px = super::tape::level_price(i);
            let bv = super::tape::level_buy_vol(i);
            let sv = super::tape::level_sell_vol(i);
            if !px.is_finite() || (bv + sv) <= 0.0 {
                continue;
            }
            let key = (px / step).floor() as i64;
            let entry = buckets.entry(key).or_insert((0.0, 0.0));
            entry.0 += bv;
            entry.1 += sv;
        }
    }

    if buckets.is_empty() {
        super::Label::at(offset_px + 8.0, close[n - 1], "T&S: waiting for live trades")
            .anchor(anchor)
            .shape(super::LABEL_TEXT_ONLY)
            .size(super::SIZE_TINY)
            .color(super::Color::rgba(15, 23, 42, 200), text_col)
            .draw();
        return;
    }

    let max_metric = match mode.as_str() {
        "Delta" => buckets
            .values()
            .fold(0.0_f64, |m, &(b, s)| m.max((b - s).abs())),
        "Split" => buckets
            .values()
            .fold(0.0_f64, |m, &(b, s)| m.max(b).max(s)),
        _ => buckets.values().fold(0.0_f64, |m, &(b, s)| m.max(b + s)),
    };
    if max_metric <= 0.0 {
        return;
    }

    let h_align = if is_left {
        super::ALIGN_LEFT
    } else {
        super::ALIGN_RIGHT
    };

    for (&key, &(bv, sv)) in &buckets {
        let bot = (key as f64) * step + pad;
        let top = ((key + 1) as f64) * step - pad;
        if top <= bot {
            continue;
        }
        let is_last = last_bucket == Some(key);
        let bdr_col = if is_last { last_col } else { transparent };
        let bdr_w = if is_last { 1 } else { 0 };

        match mode.as_str() {
            "Delta" => {
                let delta = bv - sv;
                let w = ((delta.abs() / max_metric) * width_px).max(3.0);
                let fill = if delta >= 0.0 { buy_col } else { sell_col };
                let mut bx = super::BoxZone::new(offset_px, top, offset_px + w, bot)
                    .anchor(anchor)
                    .fill(fill)
                    .border(bdr_col, bdr_w, super::LINE_SOLID);
                if show_text && w >= 26.0 {
                    let sign = if delta >= 0.0 { "+" } else { "" };
                    let txt = format!("{sign}{delta:.qty_dec$}");
                    bx = bx
                        .text(&txt, text_col)
                        .text_align(h_align, super::VALIGN_CENTER, super::SIZE_TINY);
                }
                bx.draw();
            }
            "Split" => {
                let mid = (bot + top) * 0.5;
                if bv > 0.0 {
                    let bw = ((bv / max_metric) * width_px).max(3.0);
                    super::BoxZone::new(offset_px, top, offset_px + bw, mid)
                        .anchor(anchor)
                        .fill(buy_col)
                        .border(bdr_col, bdr_w, super::LINE_SOLID)
                        .draw();
                }
                if sv > 0.0 {
                    let sw = ((sv / max_metric) * width_px).max(3.0);
                    super::BoxZone::new(offset_px, mid, offset_px + sw, bot)
                        .anchor(anchor)
                        .fill(sell_col)
                        .border(bdr_col, bdr_w, super::LINE_SOLID)
                        .draw();
                }
                if show_text {
                    let tot = bv + sv;
                    let w = ((bv.max(sv) / max_metric) * width_px).max(3.0);
                    if w >= 28.0 {
                        let txt = format!("{tot:.qty_dec$}");
                        super::BoxZone::new(offset_px, top, offset_px + w, bot)
                            .anchor(anchor)
                            .fill(transparent)
                            .border(transparent, 0, super::LINE_SOLID)
                            .text(&txt, text_col)
                            .text_align(h_align, super::VALIGN_CENTER, super::SIZE_TINY)
                            .draw();
                    }
                }
            }
            _ => {
                let tot = bv + sv;
                let tot_w = ((tot / max_metric) * width_px).max(3.0);
                let buy_w = tot_w * (bv / tot);
                if buy_w >= 0.5 {
                    super::BoxZone::new(offset_px, top, offset_px + buy_w, bot)
                        .anchor(anchor)
                        .fill(buy_col)
                        .border(transparent, 0, super::LINE_SOLID)
                        .draw();
                }
                if tot_w - buy_w >= 0.5 {
                    super::BoxZone::new(offset_px + buy_w, top, offset_px + tot_w, bot)
                        .anchor(anchor)
                        .fill(sell_col)
                        .border(transparent, 0, super::LINE_SOLID)
                        .draw();
                }
                if is_last || (show_text && tot_w >= 26.0) {
                    let mut overlay = super::BoxZone::new(offset_px, top, offset_px + tot_w, bot)
                        .anchor(anchor)
                        .fill(transparent)
                        .border(bdr_col, bdr_w, super::LINE_SOLID);
                    if show_text && tot_w >= 26.0 {
                        let txt = format!("{tot:.qty_dec$}");
                        overlay = overlay
                            .text(&txt, text_col)
                            .text_align(h_align, super::VALIGN_CENTER, super::SIZE_TINY);
                    }
                    overlay.draw();
                }
            }
        }
    }
}
"#;

    #[test]
    fn live_tape_profile_on_chart_compiles_and_renders_visible_bars() {
        let (p_spec, p_diags) =
            parse_study_source_spec_with_diagnostics(LIVE_TAPE_PROFILE_SCRIPT, "T&SP");
        assert!(p_diags.is_empty(), "unexpected diagnostics: {p_diags:?}");
        assert!(p_spec.capabilities.has(StudyCapabilities::ORDER_FLOW));
        assert!(p_spec.capabilities.has(StudyCapabilities::VIEWPORT));
        assert!(StudySettings::defaults(&p_spec.inputs).is_ok());

        let (p_prev_diags, _p_summary, p_tel) =
            run_offline_preview_check(LIVE_TAPE_PROFILE_SCRIPT, PreviewFixturePreset::Uptrend);
        assert!(
            p_prev_diags.is_empty(),
            "unexpected preview diagnostics: {p_prev_diags:?}"
        );
        let p_tel = p_tel.expect("profile telemetry");
        assert!(
            p_tel.scene_object_count >= 5,
            "expected visible price-level histogram boxes, got {}",
            p_tel.scene_object_count
        );
    }

    #[test]
    fn cloud_origin_manifest_persists_and_tracks_available_updates() {
        let root = std::env::temp_dir().join(format!(
            "aeris_cloud_study_store_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let _ = fs::remove_dir_all(&root).ok();
        let store = StudyProjectStore::new(&root);

        let mut library = StudyProjectLibrary::new();
        library
            .create_from_template(
                "user.cloud_demo",
                "Cloud Demo",
                StudyProjectTemplate::StatelessOverlay,
            )
            .expect("create project");
        let project = library.get("user.cloud_demo").expect("project").clone();
        store.save_project(&project).expect("save project");

        let summary = aeris_account_runtime::CloudScriptSummary {
            script_id: "scr_01testcloud".to_string(),
            name: "Cloud Demo".to_string(),
            short_title: Some("CDEMO".to_string()),
            description: "Open-source test indicator".to_string(),
            kind: "indicator".to_string(),
            visibility: "public".to_string(),
            publisher_id: "sub_alice".to_string(),
            publisher_name: "Alice Trader".to_string(),
            official: false,
            latest_version: 1,
            latest_sdk_epoch: aeris_study_sdk::STUDY_SDK_COMPATIBILITY_EPOCH,
            latest_script_version: 2,
            latest_source_sha256: source_sha256_hex(&project.source),
            latest_changelog: "Initial release".to_string(),
            capabilities: Vec::new(),
            tags: Vec::new(),
            installs: 0,
            created_at: "2026-12-03T00:00:00Z".to_string(),
            updated_at: "2026-12-03T00:00:00Z".to_string(),
        };

        let published = store
            .record_cloud_publish(&project.manifest.identifier, &summary)
            .expect("record cloud publish");
        let cloud = published.manifest.cloud.as_ref().expect("cloud origin");
        assert_eq!(cloud.cloud_id, "scr_01testcloud");
        assert_eq!(cloud.publisher_name, "Alice Trader");
        assert_eq!(cloud.installed_version, 1);
        assert_eq!(cloud.latest_known_version, None);
        assert!(!cloud.has_update());
        assert!(!cloud.official);
        let manifest_json = fs::read_to_string(
            store
                .project_dir(&project.manifest.identifier)
                .expect("project dir")
                .join(MANIFEST_FILE_NAME),
        )
        .expect("manifest json");
        assert!(
            !manifest_json.contains("\"official\""),
            "a non-official origin keeps the manifest bytes released versions wrote"
        );

        let installed = store.list_installed_cloud_versions();
        assert_eq!(installed.len(), 1);
        assert_eq!(installed[0].0, "user.cloud_demo");
        assert_eq!(installed[0].1.script_id, "scr_01testcloud");
        assert_eq!(installed[0].1.installed_version, 1);

        let updates = vec![aeris_account_runtime::CloudScriptUpdate {
            script_id: "scr_01testcloud".to_string(),
            installed_version: 1,
            latest_version: 2,
            publisher_name: "Alice Trader".to_string(),
            official: true,
            name: "Cloud Demo".to_string(),
            latest_sdk_epoch: aeris_study_sdk::STUDY_SDK_COMPATIBILITY_EPOCH,
            latest_source_sha256: source_sha256_hex(&project.source),
            latest_changelog: "Added adaptive band".to_string(),
            updated_at: "2026-12-03T01:00:00Z".to_string(),
        }];
        let changed = store.record_available_updates(&updates);
        assert_eq!(changed.len(), 1);

        let reloaded = store
            .load_project_manifest("user.cloud_demo")
            .expect("reloaded manifest");
        let reloaded_cloud = reloaded.cloud.expect("reloaded cloud origin");
        assert_eq!(reloaded_cloud.installed_version, 1);
        assert_eq!(reloaded_cloud.latest_known_version, Some(2));
        assert!(reloaded_cloud.has_update());
        assert!(reloaded_cloud.official);

        let _ = fs::remove_dir_all(&root).ok();
    }

    /// Guest probe for theme contrast, the viewport transform and box text controls.
    const SDK_V2_THEME_VIEWPORT_PROBE_SOURCE: &str = r#"//@version=2
// @output: contrast_ok | Contrast Check | line | #22c55e
// @output: lin_err | Linear Roundtrip Error | line | #38bdf8
// @output: log_err | Log Roundtrip Error | line | #a855f7
// @output: text_w | Measured Text Width | line | #f59e0b
indicator!(title = "SDK v2 Probe", overlay = true);

pub fn run(ctx: &mut super::Ctx<'_>) {
    let n = ctx.len();
    if n == 0 {
        return;
    }

    // 1. Theme & Contrast verification
    let dark_fill = super::Color::rgb(12, 16, 24);
    let light_fill = super::Color::rgb(245, 248, 252);
    let faint_white_on_bg = super::Color::rgba(255, 255, 255, 25);
    let c_dark = dark_fill.contrast_text();
    let c_light = light_fill.contrast_text();
    let c_semi = faint_white_on_bg.contrast_text();
    let is_dark = super::theme::is_dark();
    let theme_ok = c_dark != c_light
        && (c_dark.to_u32() >> 24) > 200
        && (c_light.to_u32() >> 24) < 64
        && (c_semi == super::Color::rgb(248, 250, 252)) == is_dark
        && super::theme::bg() != super::theme::fg()
        && super::theme::bull() != super::theme::bear()
        && super::theme::surface().to_u32() != 0
        && super::theme::muted_fg().to_u32() != 0
        && super::theme::grid().to_u32() != 0
        && super::theme::accent().to_u32() != 0;

    // 2. Viewport coordinate transform round-trip
    let p_mid = 0.5 * (super::viewport::price_min() + super::viewport::price_max());
    let y_mid = super::viewport::price_to_y(p_mid);
    let p_rt = super::viewport::y_to_price(y_mid);
    let rt_err = (p_rt - p_mid).abs();
    let y_top = super::viewport::price_to_y(super::viewport::price_max());
    let y_bot = super::viewport::price_to_y(super::viewport::price_min());
    let expected_bot = super::viewport::pane_height_px() - 1.0;
    let vp_ok = y_top.abs() < 1e-6 && (y_bot - expected_bot).abs() < 1e-6;

    // 3. Calibrated text::measure & BoxZone overflow/padding/auto_contrast
    let (w_empty, h_empty) = super::text::measure("", super::SIZE_NORMAL);
    let (w_small, h_small) = super::text::measure("123.45", super::SIZE_TINY);
    let (w_wide, h_wide) = super::text::measure("WIDE PROFILE LABEL", super::SIZE_LARGE);
    let measure_ok = w_empty == 0.0 && h_empty == 0.0 && w_wide > w_small && h_wide > h_small;

    super::BoxZone::new(0.0, 110.0, 24.0, 100.0)
        .anchor_right()
        .fill(super::theme::bull().with_alpha(180))
        .text("HIDDEN_OVERFLOW", super::theme::fg())
        .text_overflow(super::OVERFLOW_HIDE)
        .text_padding(6.5)
        .text_auto_contrast(true)
        .draw();

    super::BoxZone::new(0.0, 100.0, 40.0, 90.0)
        .anchor_right()
        .fill(super::theme::bear())
        .text("CLIPPED", super::theme::fg())
        .text_overflow(super::OVERFLOW_CLIP)
        .text_padding(3.0)
        .text_auto_contrast(false)
        .draw();

    let last = n - 1;
    let ok_val = if theme_ok && vp_ok && measure_ok && super::viewport::pane_width_px() > 0.0 {
        1.0
    } else {
        0.0
    };
    ctx.plot(0, last, ok_val);
    if !super::viewport::is_log_scale() {
        ctx.plot(1, last, rt_err);
    } else {
        ctx.plot(2, last, rt_err);
    }
    ctx.plot(3, last, w_wide);
}
"#;

    #[test]
    fn sdk_v2_theme_contrast_viewport_roundtrip_and_box_text_controls_work() {
        let source = SDK_V2_THEME_VIEWPORT_PROBE_SOURCE;
        let fixture = StudyPreviewFixture::generate(PreviewFixturePreset::Uptrend, 64, 60);
        let parsed = parse_study_source_spec_with_diagnostics(source, "SDKv2Probe");
        assert!(parsed.1.is_empty(), "diagnostics: {:?}", parsed.1);
        assert!(parsed.0.capabilities.has(StudyCapabilities::VIEWPORT));

        let artifact = compile_study_source_to_wasm(source).expect("sdk v2 probe compiles to wasm");
        let limits = StudySandboxLimits::default();
        let dark_extras = aeris_study_sdk::wasm_runtime::WasmExecutionExtras {
            theme: Some(aeris_study_sdk::StudyThemePalette::default()),
            viewport_geometry: Some(aeris_study_sdk::StudyViewportGeometry {
                pane_width_px: 1000.0,
                pane_height_px: 500.0,
                dpr: 2.0,
                price_min: 80.0,
                price_max: 160.0,
                is_log_scale: false,
                bar_spacing_px: 10.0,
                ..Default::default()
            }),
            ..Default::default()
        };
        let meta = aeris_study_sdk::wasm_runtime::WasmStudyMeta {
            timeframe_seconds: 60,
            price_scale: fixture.bars.price_scale,
            quantity_scale: fixture.bars.quantity_scale,
            ..Default::default()
        };
        let res_dark_lin = artifact
            .compiled
            .execute_columnar_complete(
                &fixture.bars,
                4,
                &[],
                &[],
                &[],
                None,
                &[],
                None,
                &meta,
                Some(&dark_extras),
                limits,
            )
            .expect("dark linear executes");
        let last = fixture.bars.len() - 1;
        assert_eq!(res_dark_lin.outputs[0][last], Some(1.0));
        assert!(res_dark_lin.outputs[1][last].expect("lin_err") < 1e-9);
        assert!(res_dark_lin.outputs[3][last].expect("text_w") > 50.0);

        let boxes = aeris_study_sdk::wasm_runtime::decode_scene_boxes(
            &res_dark_lin.scene_bytes,
            &fixture.bars,
        );
        assert_eq!(boxes.len(), 2);
        assert_eq!(
            boxes[0].text_overflow,
            aeris_study_sdk::StudyTextOverflow::Hide
        );
        assert_eq!(boxes[0].text_padding_millipx, 6_500);
        assert!(boxes[0].text_auto_contrast);
        assert_eq!(
            boxes[1].text_overflow,
            aeris_study_sdk::StudyTextOverflow::Clip
        );
        assert_eq!(boxes[1].text_padding_millipx, 3_000);
        assert!(!boxes[1].text_auto_contrast);

        // Now flip to Light theme & Log scale: semi-transparent white contrast flips from light to dark!
        let mut light_log_extras = dark_extras;
        light_log_extras.theme = Some(aeris_study_sdk::StudyThemePalette {
            is_dark: false,
            bg: aeris_study_sdk::StudyColor::rgb(255, 255, 255),
            fg: aeris_study_sdk::StudyColor::rgb(15, 23, 42),
            ..Default::default()
        });
        light_log_extras.viewport_geometry = Some(aeris_study_sdk::StudyViewportGeometry {
            is_log_scale: true,
            ..light_log_extras.viewport_geometry.unwrap()
        });
        let res_light_log = artifact
            .compiled
            .execute_columnar_complete(
                &fixture.bars,
                4,
                &[],
                &[],
                &[],
                None,
                &[],
                None,
                &meta,
                Some(&light_log_extras),
                limits,
            )
            .expect("light log executes");
        assert_eq!(res_light_log.outputs[0][last], Some(1.0));
        assert!(res_light_log.outputs[2][last].expect("log_err") < 1e-6);
    }

    /// Guest probe for persistent state, the time slice and trap isolation.
    const SDK_V2_STATEFUL_PROBE_SOURCE: &str = r#"//@version=2
// @input: mult | int | 1 | Multiplier | min=1 | max=100
// @input: trigger_trap | bool | false | Force Trap
// @output: reason_out | Reason | line | #22c55e
// @output: dirty_out | Dirty From | line | #38bdf8
// @output: state_calls | Persistent Calls | line | #a855f7
// @output: time_ok | Time Ms Match | line | #f59e0b
indicator!(title = "Stateful v2 Probe", overlay = false);

#[derive(Default)]
struct CounterState {
    calls: u32,
    ticks: u32,
}

pub fn run(ctx: &mut super::Ctx<'_>) {
    let n = ctx.len();
    if n == 0 {
        return;
    }
    if ctx.bool("trigger_trap", false) {
        panic!("intentional guest trap for isolation test");
    }
    let mult = ctx.int("mult", 1) as f64;
    let reason = ctx.update_reason();
    let dirty = ctx.dirty_from();
    let time_ms = ctx.time();
    let time_valid = time_ms.len() == n && n >= 2 && time_ms[1] > time_ms[0];

    let st = ctx.state::<CounterState>();
    if reason == super::UPDATE_FULL {
        *st = CounterState::default();
    }
    st.calls += 1;
    if reason == super::UPDATE_TICK {
        st.ticks += 1;
    }
    let val = f64::from(st.calls) * mult + f64::from(st.ticks) * 0.01;
    let last = n - 1;
    ctx.plot(0, last, f64::from(reason));
    ctx.plot(1, last, dirty as f64);
    ctx.plot(2, last, val);
    ctx.plot(3, last, if time_valid { 1.0 } else { 0.0 });
}
"#;

    #[test]
    fn sdk_v2_persistent_state_time_slice_and_fault_recovery_work_in_wasm() {
        let source = SDK_V2_STATEFUL_PROBE_SOURCE;
        let fixture = StudyPreviewFixture::generate(PreviewFixturePreset::Uptrend, 32, 60);
        let artifact = compile_study_source_to_wasm(source).expect("stateful v2 script compiles");
        let limits = StudySandboxLimits::default();
        let mut run = artifact
            .compiled
            .instantiate_run(limits)
            .expect("instantiate run");
        let last = fixture.bars.len() - 1;

        let base_meta = aeris_study_sdk::wasm_runtime::WasmStudyMeta {
            timeframe_seconds: 60,
            price_scale: fixture.bars.price_scale,
            quantity_scale: fixture.bars.quantity_scale,
            update_reason: aeris_market_runtime::study::StudyUpdateReason::Full,
            dirty_from: 0,
            ..Default::default()
        };

        let names = &aeris_study_sdk::wasm_runtime::WasmExecutionExtras {
            param_names: vec!["mult".to_string(), "trigger_trap".to_string()],
            ..Default::default()
        };
        let bars = &fixture.bars;

        // 1. UPDATE_FULL
        let r0 = plain_wave(&mut run, bars, 4, &[1.0, 0.0], &base_meta, names).expect("full");
        assert_eq!(r0.outputs[0][last], Some(0.0));
        assert_eq!(r0.outputs[1][last], Some(0.0));
        assert_eq!(r0.outputs[2][last], Some(1.0));
        assert_eq!(r0.outputs[3][last], Some(1.0));
        let mem_after_full = run.memory_byte_len();

        // 2. 50 repeated UPDATE_TICK waves: state increments and guest memory never leaks!
        let tick_meta = aeris_study_sdk::wasm_runtime::WasmStudyMeta {
            is_realtime: true,
            is_confirmed_bar: false,
            update_reason: aeris_market_runtime::study::StudyUpdateReason::Tick,
            dirty_from: last,
            ..base_meta.clone()
        };
        let mut last_tick_val = 0.0_f64;
        for _ in 0..50 {
            let r = plain_wave(&mut run, bars, 4, &[1.0, 0.0], &tick_meta, names).expect("tick");
            assert_eq!(r.outputs[0][last], Some(3.0));
            assert_eq!(r.outputs[1][last], Some(row_f64(last)));
            last_tick_val = r.outputs[2][last].expect("val");
        }
        assert!((last_tick_val - 51.50).abs() < 1e-6, "got {last_tick_val}");
        assert_eq!(
            run.memory_byte_len(),
            mem_after_full,
            "reusable wave scratch arena must prevent linear memory growth across ticks"
        );

        // 3. UPDATE_VIEWPORT & UPDATE_INPUT preserve state!
        let vp_meta = aeris_study_sdk::wasm_runtime::WasmStudyMeta {
            update_reason: aeris_market_runtime::study::StudyUpdateReason::Viewport,
            dirty_from: fixture.bars.len(),
            ..base_meta.clone()
        };
        let r_vp = plain_wave(&mut run, bars, 4, &[1.0, 0.0], &vp_meta, names).expect("viewport");
        assert_eq!(r_vp.outputs[0][last], Some(4.0));
        assert_eq!(r_vp.outputs[1][last], Some(row_f64(fixture.bars.len())));
        assert!((r_vp.outputs[2][last].unwrap() - 52.50).abs() < 1e-6);

        let input_meta = aeris_study_sdk::wasm_runtime::WasmStudyMeta {
            update_reason: aeris_market_runtime::study::StudyUpdateReason::Input,
            dirty_from: 0,
            ..base_meta.clone()
        };
        let r_in = plain_wave(&mut run, bars, 4, &[2.0, 0.0], &input_meta, names).expect("input");
        assert_eq!(r_in.outputs[0][last], Some(1.0));
        assert!((r_in.outputs[2][last].unwrap() - (53.0 * 2.0 + 0.50)).abs() < 1e-6);

        // 4. Guest panic traps safely without crashing host and fresh re-instantiation starts clean.
        let trap_err = plain_wave(&mut run, bars, 4, &[1.0, 1.0], &tick_meta, names)
            .expect_err("panic inside script must return WasmSandboxError");
        assert!(format!("{trap_err}").contains("trap") || !format!("{trap_err}").is_empty());
        let mut clean_run = artifact
            .compiled
            .instantiate_run(limits)
            .expect("re-instantiate");
        let r_clean = clean_run
            .execute_wave(
                &fixture.bars,
                4,
                &[1.0, 0.0],
                &[],
                &[],
                None,
                &[],
                None,
                &base_meta,
                None,
            )
            .expect("clean wave after trap");
        assert_eq!(r_clean.outputs[2][last], Some(1.0));
    }

    const FOOTPRINT_VOLUME_PROFILE_V2_SCRIPT: &str = r#"//@version=2
// @require: footprint
// @input: width_px | int | 120 | Profile Width (px) | min=40 | max=320
// @input: show_labels | bool | true | Show Level Labels
// @output: poc_price | POC Price | line | #facc15
indicator!(title = "Footprint Volume/Delta Profile v2", shorttitle = "FP Profile", overlay = true);

#[derive(Default)]
struct ProfileCache {
    cached_bar_count: usize,
    levels: Vec<(f64, f64, f64)>, // (price, buy_vol, sell_vol)
    max_vol: f64,
    poc_px: f64,
}

pub fn run(ctx: &mut super::Ctx<'_>) {
    let n = ctx.len();
    if n == 0 {
        return;
    }
    let width_px = ctx.int("width_px", 120).clamp(40, 320) as f64;
    let show_labels = ctx.bool("show_labels", true);
    let reason = ctx.update_reason();
    let dirty = ctx.dirty_from();
    let close_slice = ctx.close();
    let fallback_close = close_slice[n - 1];
    let times_ms = ctx.time();
    let _last_bar_ms = times_ms[n - 1];

    // Update cached profile levels ONLY on data waves (never rescan footprint SoA on UPDATE_VIEWPORT!).
    let poc_px = {
        let st = ctx.state::<ProfileCache>();
        if reason != super::UPDATE_VIEWPORT {
            let mut by_level: Vec<(f64, f64, f64)> = Vec::new();
            let scan_start = if reason == super::UPDATE_FULL || reason == super::UPDATE_INPUT || dirty == 0 {
                st.levels.clear();
                0
            } else {
                dirty.min(n)
            };
            if scan_start == 0 {
                for bar_idx in 0..n {
                    if !super::of::has_data(bar_idx) {
                        continue;
                    }
                    let lvl_cnt = super::of::level_count(bar_idx);
                    for li in 0..lvl_cnt {
                        let px = super::of::level_price(bar_idx, li);
                        let bv = super::of::level_buy_vol(bar_idx, li);
                        let sv = super::of::level_sell_vol(bar_idx, li);
                        if let Some(existing) = by_level.iter_mut().find(|e| (e.0 - px).abs() < 1e-9) {
                            existing.1 += bv;
                            existing.2 += sv;
                        } else {
                            by_level.push((px, bv, sv));
                        }
                    }
                }
                st.levels = by_level;
            } else {
                for li in 0..super::of::level_count(n - 1) {
                    let px = super::of::level_price(n - 1, li);
                    let bv = super::of::level_buy_vol(n - 1, li);
                    let sv = super::of::level_sell_vol(n - 1, li);
                    if let Some(existing) = st.levels.iter_mut().find(|e| (e.0 - px).abs() < 1e-9) {
                        existing.1 = existing.1.max(bv);
                        existing.2 = existing.2.max(sv);
                    } else {
                        st.levels.push((px, bv, sv));
                    }
                }
            }
            st.cached_bar_count = n;
            let mut best_v = 0.0_f64;
            let mut best_p = fallback_close;
            for &(px, bv, sv) in &st.levels {
                let tot = bv + sv;
                if tot > best_v {
                    best_v = tot;
                    best_p = px;
                }
            }
            st.max_vol = best_v.max(1.0);
            st.poc_px = best_p;
        }
        st.poc_px
    };

    if reason != super::UPDATE_VIEWPORT {
        let plot_from = if reason == super::UPDATE_FULL || reason == super::UPDATE_INPUT { 0 } else { dirty.min(n) };
        for i in plot_from..n {
            ctx.plot(0, i, poc_px);
        }
    }

    // Draw viewport/theme-adapted boxes (works purely from cached profile levels on pan/zoom!).
    let row_step = super::of::level_step(n - 1).max(0.25);
    let bull = super::theme::bull().with_alpha(190);
    let bear = super::theme::bear().with_alpha(190);
    let label_fg = super::theme::fg();
    let st = ctx.state::<ProfileCache>();
    let levels_len = st.levels.len();
    let max_vol = st.max_vol;
    for idx in 0..levels_len {
        let (px, bv, sv) = st.levels[idx];
        let tot = bv + sv;
        if tot <= 0.0 {
            continue;
        }
        let y_top = super::viewport::price_to_y(px + row_step * 0.5);
        let y_bot = super::viewport::price_to_y(px - row_step * 0.5);
        let _row_h_px = (y_bot - y_top).abs();
        let w = ((tot / max_vol) * width_px).max(4.0);
        let delta = bv - sv;
        let fill = if delta >= 0.0 { bull } else { bear };
        let txt = format!("{tot:.0}");
        let (tw, _th) = super::text::measure(&txt, super::SIZE_TINY);
        let border = if (px - poc_px).abs() < 1e-9 {
            super::theme::accent()
        } else {
            super::theme::grid()
        };
        let mut bx = super::BoxZone::new(0.0, px + row_step * 0.45, w, px - row_step * 0.45)
            .anchor_right()
            .fill(fill)
            .border(border, 1, super::LINE_SOLID);
        if show_labels && tw + 6.0 <= w {
            bx = bx
                .text(&txt, label_fg.contrast_text())
                .text_align(super::ALIGN_RIGHT, super::VALIGN_CENTER, super::SIZE_TINY)
                .text_overflow(super::OVERFLOW_HIDE)
                .text_auto_contrast(true);
        } else {
            bx = bx.text_overflow(super::OVERFLOW_HIDE);
        }
        bx.draw();
    }
}
"#;

    /// 500 uptrend bars whose footprint covers only the newest 20, five levels each, so the
    /// first 480 bars must report `has_data == false` and `level_count == 0`.
    fn partial_footprint_fixture() -> (
        StudyPreviewFixture,
        aeris_study_sdk::wasm_runtime::WasmFootprintSoa,
    ) {
        let fixture = StudyPreviewFixture::generate(PreviewFixturePreset::Uptrend, 500, 60);
        let n = fixture.bars.len();
        let mut bar_offsets = Vec::with_capacity(n + 1);
        let mut has_data = vec![0_u8; n];
        let mut level_steps = vec![0.0_f64; n];
        let mut prices = Vec::new();
        let mut buy_vols = Vec::new();
        let mut sell_vols = Vec::new();
        bar_offsets.push(0_u32);
        for i in 0..n {
            if i >= 480 {
                has_data[i] = 1;
                level_steps[i] = 0.5;
                for lvl in 0..5 {
                    prices.push(100.0 + f64::from(lvl) * 0.5);
                    buy_vols.push(20.0 + f64::from(lvl) * 5.0);
                    sell_vols.push(12.0 + f64::from(lvl) * 2.0);
                }
            }
            bar_offsets.push(u32::try_from(prices.len()).unwrap());
        }
        let fp_soa = aeris_study_sdk::wasm_runtime::WasmFootprintSoa {
            bar_offsets,
            has_data,
            level_steps,
            prices,
            buy_vols,
            sell_vols,
        };
        (fixture, fp_soa)
    }

    #[test]
    fn sdk_v2_footprint_soa_reports_uncovered_bars_in_the_guest() {
        let (fixture, fp_soa) = partial_footprint_fixture();
        let cov_src = r#"//@version=2
// @require: footprint
// @output: cov | Coverage | line | #22c55e
indicator!(title = "FP Cov", overlay = false);
pub fn run(ctx: &mut super::Ctx<'_>) {
    for i in 0..ctx.len() {
        let ok = if super::of::has_data(i) {
            f64::from(super::of::level_count(i) as u32)
        } else {
            assert_eq!(super::of::level_count(i), 0);
            0.0
        };
        ctx.plot(0, i, ok);
    }
}
"#;
        let cov_wasm = compile_study_source_to_wasm(cov_src).expect("fp cov compiles");
        let cov_res = cov_wasm
            .compiled
            .execute_columnar_complete(
                &fixture.bars,
                1,
                &[],
                &[],
                &[],
                None,
                &[],
                None,
                &aeris_study_sdk::wasm_runtime::WasmStudyMeta::default(),
                Some(&aeris_study_sdk::wasm_runtime::WasmExecutionExtras {
                    footprint: Some(fp_soa),
                    ..Default::default()
                }),
                StudySandboxLimits::default(),
            )
            .expect("fp cov executes");
        assert_eq!(cov_res.outputs[0][0], Some(0.0));
        assert_eq!(cov_res.outputs[0][479], Some(0.0));
        assert_eq!(cov_res.outputs[0][480], Some(5.0));
    }

    /// Benchmarks the Volume/Delta Profile v2 across Full + 100 Viewport + 100 Tick waves.
    #[test]
    fn sdk_v2_footprint_soa_and_refactored_profile_benchmark() {
        let (spec, diags) =
            parse_study_source_spec_with_diagnostics(FOOTPRINT_VOLUME_PROFILE_V2_SCRIPT, "FPProf");
        assert!(diags.is_empty(), "diagnostics: {diags:?}");
        assert!(spec.capabilities.has(StudyCapabilities::FOOTPRINT));
        assert!(spec.capabilities.has(StudyCapabilities::VIEWPORT));
        let (fixture, fp_soa) = partial_footprint_fixture();
        let n = fixture.bars.len();
        let artifact = compile_study_source_to_wasm(FOOTPRINT_VOLUME_PROFILE_V2_SCRIPT)
            .expect("refactored profile compiles");
        let mut run = artifact
            .compiled
            .instantiate_run(StudySandboxLimits::default())
            .expect("instantiate profile");
        let full_meta = aeris_study_sdk::wasm_runtime::WasmStudyMeta {
            timeframe_seconds: 60,
            price_scale: fixture.bars.price_scale,
            quantity_scale: fixture.bars.quantity_scale,
            update_reason: aeris_market_runtime::study::StudyUpdateReason::Full,
            dirty_from: 0,
            ..Default::default()
        };
        let mut extras = aeris_study_sdk::wasm_runtime::WasmExecutionExtras {
            theme: Some(aeris_study_sdk::StudyThemePalette::default()),
            viewport_geometry: Some(aeris_study_sdk::StudyViewportGeometry {
                pane_width_px: 1200.0,
                pane_height_px: 600.0,
                dpr: 2.0,
                price_min: 98.0,
                price_max: 105.0,
                is_log_scale: false,
                bar_spacing_px: 10.0,
                ..Default::default()
            }),
            footprint: Some(fp_soa),
            ..Default::default()
        };
        let full_res = plain_wave(&mut run, &fixture.bars, 1, &[], &full_meta, &extras)
            .expect("profile full wave");
        assert!(full_res.scene_object_count >= 5);
        assert_eq!(full_res.outputs[0][n - 1], Some(102.0));

        let vp_meta = aeris_study_sdk::wasm_runtime::WasmStudyMeta {
            update_reason: aeris_market_runtime::study::StudyUpdateReason::Viewport,
            dirty_from: n,
            ..full_meta.clone()
        };
        let vp_started = std::time::Instant::now();
        let mut vp_fuel_total = 0_u64;
        for step in 0..100 {
            if let Some(geom) = extras.viewport_geometry.as_mut() {
                geom.price_min = 98.0 + f64::from(step) * 0.01;
                geom.price_max = 105.0 + f64::from(step) * 0.01;
            }
            let r = plain_wave(&mut run, &fixture.bars, 1, &[], &vp_meta, &extras)
                .expect("viewport wave");
            vp_fuel_total = vp_fuel_total.saturating_add(r.fuel_consumed);
        }
        let vp_avg_us = vp_started.elapsed().as_micros() / 100;

        let tick_meta = aeris_study_sdk::wasm_runtime::WasmStudyMeta {
            is_realtime: true,
            is_confirmed_bar: false,
            update_reason: aeris_market_runtime::study::StudyUpdateReason::Tick,
            dirty_from: n - 1,
            ..full_meta
        };
        let tick_started = std::time::Instant::now();
        let mut tick_fuel_total = 0_u64;
        for _ in 0..100 {
            let r = plain_wave(&mut run, &fixture.bars, 1, &[], &tick_meta, &extras)
                .expect("tick wave");
            tick_fuel_total = tick_fuel_total.saturating_add(r.fuel_consumed);
        }
        let tick_avg_us = tick_started.elapsed().as_micros() / 100;

        println!(
            "[BENCH] Profile v2 (500 bars): full_fuel={} full={}us | viewport_avg_fuel={} avg={}us | tick_avg_fuel={} avg={}us",
            full_res.fuel_consumed,
            full_res.elapsed_micros,
            vp_fuel_total / 100,
            vp_avg_us,
            tick_fuel_total / 100,
            tick_avg_us
        );
        assert!(
            vp_fuel_total / 100 < full_res.fuel_consumed,
            "viewport pan/zoom must consume less fuel than full rebuild"
        );
        assert!(
            tick_fuel_total / 100 < full_res.fuel_consumed,
            "incremental tick must consume less fuel than full rebuild"
        );
    }

    #[test]
    fn wasm_v2_circle_polygon_fill_and_viewport_bar_x_round_trip() {
        let source = r#"//@version=2
// @output: v | Test | line | linewidth=1
indicator!("CirclePolyViewport", overlay = true);

pub fn run(ctx: &mut super::Ctx<'_>) {
    let n = ctx.len();
    for i in 0..n {
        ctx.plot(0, i, ctx.close()[i]);
    }
    let px = super::viewport::bar_to_x(2.5);
    let back = super::viewport::x_to_bar(px);
    if (back - 2.5).abs() < 1e-6 {
        super::Circle::at(2.0, ctx.close()[0], 24.0)
            .sector(0.0, core::f64::consts::PI)
            .fill(super::theme::bull().with_alpha(200))
            .stroke(super::theme::bull(), 2)
            .text("500")
            .text_overflow(super::OVERFLOW_HIDE)
            .text_auto_contrast(true)
            .draw();
    }
    super::Polyline::new()
        .point(0.0, 100.0)
        .point(2.0, 105.0)
        .point(2.0, 102.0)
        .point(1.0, 102.0)
        .point(1.0, 98.0)
        .point(0.0, 98.0)
        .closed(true)
        .color(super::theme::accent())
        .fill(super::theme::accent().with_alpha(90))
        .draw();
}
"#;
        let artifact = compile_study_source_to_wasm(source).expect("circle/poly/viewport compiles");
        let mut run = artifact
            .compiled
            .instantiate_run(StudySandboxLimits::default())
            .expect("instantiate circle/poly/viewport wasm");
        let fixture = StudyPreviewFixture::generate(PreviewFixturePreset::Uptrend, 20, 60);
        let meta = aeris_study_sdk::wasm_runtime::WasmStudyMeta {
            price_scale: fixture.bars.price_scale,
            quantity_scale: fixture.bars.quantity_scale,
            timeframe_seconds: 60,
            update_reason: aeris_market_runtime::study::StudyUpdateReason::Full,
            dirty_from: 0,
            ..Default::default()
        };
        let extras = aeris_study_sdk::wasm_runtime::WasmExecutionExtras {
            theme: Some(aeris_study_sdk::StudyThemePalette::default()),
            viewport_geometry: Some(aeris_study_sdk::StudyViewportGeometry {
                pane_width_px: 1000.0,
                pane_height_px: 500.0,
                dpr: 1.0,
                price_min: 95.0,
                price_max: 115.0,
                is_log_scale: false,
                bar_spacing_px: 12.0,
                x_bar0_px: 120.0,
                ..Default::default()
            }),
            ..Default::default()
        };
        let res = run
            .execute_wave(
                &fixture.bars,
                1,
                &[],
                &[],
                &[],
                None,
                &[],
                None,
                &meta,
                Some(&extras),
            )
            .expect("execute circle/poly/viewport");
        let objects =
            aeris_study_sdk::wasm_runtime::decode_scene_objects(&res.scene_bytes, &fixture.bars);
        assert!(objects.iter().any(|o| matches!(
            o,
            aeris_market_runtime::study::StudySceneObject::Circle(c)
                if c.text.as_deref() == Some("500")
                    && c.text_auto_contrast
                    && (c.sweep_angle_rad - core::f64::consts::PI).abs() < 1e-6
        )));
        assert!(objects.iter().any(|o| matches!(
            o,
            aeris_market_runtime::study::StudySceneObject::Polyline(p)
                if p.closed && p.fill_color.is_some() && p.points.len() == 6
        )));
    }

    #[test]
    fn large_trades_template_compiles_and_runs_within_budget() {
        let (_, source) = aeris_study_sdk::project::StudyProjectTemplate::LargeTrades
            .scaffold("user.large_trades_bench", "Large Trades Template");
        let artifact =
            compile_study_source_to_wasm(&source).expect("large trades template compiles");
        let mut run = artifact
            .compiled
            .instantiate_run(StudySandboxLimits::default())
            .expect("instantiate large trades template");
        let fixture = StudyPreviewFixture::generate(PreviewFixturePreset::Uptrend, 200, 60);
        let meta = aeris_study_sdk::wasm_runtime::WasmStudyMeta {
            price_scale: fixture.bars.price_scale,
            quantity_scale: fixture.bars.quantity_scale,
            timeframe_seconds: 60,
            update_reason: aeris_market_runtime::study::StudyUpdateReason::Full,
            dirty_from: 0,
            ..Default::default()
        };
        let mut packed_trades = Vec::with_capacity(20 * 4);
        for i in 0_u8..20 {
            let t_ms = num_traits::ToPrimitive::to_f64(
                &(fixture.bars.timestamps_unix_nanos[190 + usize::from(i % 10)] / 1_000_000),
            )
            .expect("millisecond timestamp converts");
            let price = 102.0 + f64::from(i) * 0.1;
            let qty = if i % 2 == 0 { 60.0 } else { 15.0 };
            packed_trades.extend_from_slice(&[t_ms, price, qty, 1.0]);
        }
        let extras = aeris_study_sdk::wasm_runtime::WasmExecutionExtras {
            theme: Some(aeris_study_sdk::StudyThemePalette::default()),
            recent_trades: Some(packed_trades),
            ..Default::default()
        };
        let res = run
            .execute_wave(
                &fixture.bars,
                1,
                &[],
                &[],
                &[],
                None,
                &[],
                None,
                &meta,
                Some(&extras),
            )
            .expect("execute large trades template");
        let objects =
            aeris_study_sdk::wasm_runtime::decode_scene_objects(&res.scene_bytes, &fixture.bars);
        let circle_count = objects
            .iter()
            .filter(|o| matches!(o, aeris_market_runtime::study::StudySceneObject::Circle(_)))
            .count();
        assert_eq!(circle_count, 10);
    }
}
