//! Phase L Foundation: versioned user-study project manifest, capability declarations,
//! starter templates, and structured compiler/runtime diagnostics for the in-app Rust Study Editor.
//!
//! This module owns pure, deterministic, bounded project metadata and template generation.
//! It performs no disk I/O, spawns no compiler processes, and loads no native libraries;
//! execution of user-authored studies remains gated behind the versioned sandbox boundary.

use crate::{MAXIMUM_STUDY_IDENTIFIER_BYTES, STUDY_SDK_COMPATIBILITY_EPOCH};
use std::collections::{BTreeMap, BTreeSet};

/// Maximum user-authored study projects retained in one workspace library.
pub const MAXIMUM_USER_STUDY_PROJECTS: usize = 64;
/// Maximum UTF-8 bytes accepted in one user study source file.
pub const MAXIMUM_STUDY_SOURCE_BYTES: usize = 256 * 1024;
/// Maximum structured diagnostics retained for one build/validation attempt.
pub const MAXIMUM_STUDY_DIAGNOSTICS: usize = 128;
/// Maximum UTF-8 bytes in a project display name.
pub const MAXIMUM_PROJECT_NAME_BYTES: usize = 96;
/// Current schema version for user study project manifests.
pub const STUDY_PROJECT_MANIFEST_VERSION: u32 = 1;
/// Current Aeris Script language version (`//@version=2`).
pub const CURRENT_AERIS_SCRIPT_VERSION: u32 = 2;

/// Kind of user-authored script declared via `indicator!`, `strategy!`, or `library!`.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum StudyScriptKind {
    #[default]
    Indicator,
    Strategy,
    Library,
}

impl StudyScriptKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Indicator => "indicator",
            Self::Strategy => "strategy",
            Self::Library => "library",
        }
    }

    #[must_use]
    pub fn from_str_id(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "indicator" | "study" => Some(Self::Indicator),
            "strategy" => Some(Self::Strategy),
            "library" | "lib" => Some(Self::Library),
            _ => None,
        }
    }
}

/// Explicit sandbox capabilities a user-authored study project may request.
///
/// Ambient OS authority (filesystem, network, subprocess, environment, credentials,
/// system wall-clock, randomness, native UI) is intentionally absent and permanently denied.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum StudyProjectCapability {
    /// Read canonical bar history and live bar updates for declared market dependencies.
    MarketBars,
    /// Read borrowed live quotes, trades, and order-book depth for declared market dependencies.
    MarketMicrostructure,
    /// Request higher/lower timeframe or cross-symbol market contexts via `MarketEngine`.
    MultiContextRequests,
    /// Mutate the bounded transactional semantic drawing scene and dashboard tables.
    SemanticScene,
    /// Observe read-only visible chart viewport range (`StudyChartContext`).
    ChartViewportContext,
    /// Emit bounded typed alert events for host-owned delivery.
    StudyAlerts,
}

/// Visibility of a cloud-published Aeris script.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum CloudStudyVisibility {
    #[default]
    Private,
    Public,
}

impl CloudStudyVisibility {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Private => "private",
            Self::Public => "public",
        }
    }

    #[must_use]
    pub fn from_str_id(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "public" => Some(Self::Public),
            "private" => Some(Self::Private),
            _ => None,
        }
    }
}

/// Cloud publication and upstream update tracking metadata for a published or installed script.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CloudStudyOrigin {
    /// Immutable server-assigned cloud identifier (e.g. `sc_...`).
    pub cloud_id: String,
    /// Immutable Cognito subject (`sub`) of the original publisher.
    pub publisher_id: String,
    /// Immutable publisher display name issued from the publisher's verified account profile.
    pub publisher_name: String,
    /// Whether the Scripts API reported the publisher as Aeris when this version was published,
    /// installed or last checked for updates.
    pub official: bool,
    /// Whether the script is publicly listed in Community Indicators or private to its publisher.
    pub visibility: CloudStudyVisibility,
    /// Monotonic published version currently installed locally (`>= 1`).
    pub installed_version: u32,
    /// Newest version reported by the cloud update checker, when newer than `installed_version`.
    pub latest_known_version: Option<u32>,
    /// Release notes / changelog for the latest known version.
    pub latest_changelog: Option<String>,
    /// Optional author description shown in the Community catalog and Publish dialog.
    pub description: Option<String>,
}

impl CloudStudyOrigin {
    /// Whether the cloud update checker has reported a version newer than `installed_version`.
    #[must_use]
    pub fn has_update(&self) -> bool {
        self.latest_known_version
            .is_some_and(|latest| latest > self.installed_version)
    }
}

/// Versioned durable manifest for one user-authored Rust study project.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StudyProjectManifest {
    pub manifest_version: u32,
    /// Stable durable study identifier (must not use the reserved `builtin.` prefix).
    pub identifier: String,
    /// Human-readable display name shown in the Study Editor and indicator menu.
    pub name: String,
    /// Optional compact badge label (`shorttitle`) shown in chart legends.
    pub short_title: Option<String>,
    /// Declared script language version (`1..=CURRENT_AERIS_SCRIPT_VERSION`).
    pub script_version: u32,
    /// Declared script kind (`Indicator`, `Strategy`, or `Library`).
    pub kind: StudyScriptKind,
    /// Whether the user starred this script in the Indicators menu (`Favorites`).
    pub favorite: bool,
    /// Exact Study SDK compatibility epoch this project targets.
    pub sdk_compatibility_epoch: u32,
    /// Monotonic durable implementation revision (`>= 1`).
    pub implementation_revision: u32,
    /// Explicit capabilities requested by this study.
    pub capabilities: BTreeSet<StudyProjectCapability>,
    /// SHA-256 hex digest of the last successfully built source, if any.
    pub last_good_source_sha256: Option<String>,
    /// SHA-256 hex digest of the last successfully admitted sandbox artifact, if any.
    pub last_good_artifact_sha256: Option<String>,
    /// Optional cloud publication / community upstream metadata (`None` for purely local drafts).
    pub cloud: Option<CloudStudyOrigin>,
}

/// Validation error for a user-authored study project manifest or source.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum StudyProjectValidationError {
    UnsupportedManifestVersion(u32),
    UnsupportedScriptVersion(u32),
    InvalidIdentifier,
    ReservedIdentifier,
    InvalidName,
    IncompatibleSdkEpoch { project_epoch: u32, host_epoch: u32 },
    InvalidImplementationRevision,
    EmptyCapabilities,
    SourceTooLarge { maximum: usize, actual: usize },
    EmptySource,
    InvalidDigest,
}

impl StudyProjectManifest {
    /// Creates a new project manifest with sensible default capabilities (`MarketBars`).
    #[must_use]
    pub fn new(identifier: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            manifest_version: STUDY_PROJECT_MANIFEST_VERSION,
            identifier: identifier.into(),
            name: name.into(),
            short_title: None,
            script_version: CURRENT_AERIS_SCRIPT_VERSION,
            kind: StudyScriptKind::Indicator,
            favorite: false,
            sdk_compatibility_epoch: STUDY_SDK_COMPATIBILITY_EPOCH,
            implementation_revision: 1,
            capabilities: BTreeSet::from([StudyProjectCapability::MarketBars]),
            last_good_source_sha256: None,
            last_good_artifact_sha256: None,
            cloud: None,
        }
    }

    /// Validates all structural, identity, epoch, capability, and digest invariants.
    ///
    /// # Errors
    /// Returns [`StudyProjectValidationError`] when any manifest invariant is violated.
    pub fn validate(&self) -> Result<(), StudyProjectValidationError> {
        if self.manifest_version != STUDY_PROJECT_MANIFEST_VERSION {
            return Err(StudyProjectValidationError::UnsupportedManifestVersion(
                self.manifest_version,
            ));
        }
        if self.script_version == 0 || self.script_version > CURRENT_AERIS_SCRIPT_VERSION {
            return Err(StudyProjectValidationError::UnsupportedScriptVersion(
                self.script_version,
            ));
        }
        let id = self.identifier.trim();
        if id.is_empty()
            || id != self.identifier
            || id.len() > MAXIMUM_STUDY_IDENTIFIER_BYTES
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        {
            return Err(StudyProjectValidationError::InvalidIdentifier);
        }
        if id.starts_with("builtin.") {
            return Err(StudyProjectValidationError::ReservedIdentifier);
        }
        let name = self.name.trim();
        if name.is_empty() || name.len() > MAXIMUM_PROJECT_NAME_BYTES {
            return Err(StudyProjectValidationError::InvalidName);
        }
        if self.sdk_compatibility_epoch != STUDY_SDK_COMPATIBILITY_EPOCH {
            return Err(StudyProjectValidationError::IncompatibleSdkEpoch {
                project_epoch: self.sdk_compatibility_epoch,
                host_epoch: STUDY_SDK_COMPATIBILITY_EPOCH,
            });
        }
        if self.implementation_revision == 0 {
            return Err(StudyProjectValidationError::InvalidImplementationRevision);
        }
        if self.capabilities.is_empty() {
            return Err(StudyProjectValidationError::EmptyCapabilities);
        }
        for digest in [
            self.last_good_source_sha256.as_deref(),
            self.last_good_artifact_sha256.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(StudyProjectValidationError::InvalidDigest);
            }
        }
        Ok(())
    }
}

/// Validates user study Rust source text bounds before saving or scheduling a build.
///
/// # Errors
/// Returns [`StudyProjectValidationError::EmptySource`] or [`StudyProjectValidationError::SourceTooLarge`].
pub fn validate_study_source(source: &str) -> Result<(), StudyProjectValidationError> {
    if source.trim().is_empty() {
        return Err(StudyProjectValidationError::EmptySource);
    }
    if source.len() > MAXIMUM_STUDY_SOURCE_BYTES {
        return Err(StudyProjectValidationError::SourceTooLarge {
            maximum: MAXIMUM_STUDY_SOURCE_BYTES,
            actual: source.len(),
        });
    }
    Ok(())
}

/// Severity level for a structured Study Editor diagnostic.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum StudyDiagnosticSeverity {
    Error,
    Warning,
    Note,
}

/// Structured compiler, validator, or runtime diagnostic anchored to source coordinates.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StudyDiagnostic {
    pub severity: StudyDiagnosticSeverity,
    pub line: u32,
    pub column: u32,
    pub code: Option<String>,
    pub message: String,
}

/// Starter templates offered by the in-app Rust Study Editor.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum StudyProjectTemplate {
    StatelessOverlay,
    StatefulRecursive,
    MultiTimeframe,
    DrawingTableDashboard,
    AlertStudy,
    LargeTrades,
}

fn stateless_overlay_source(identifier: &str, name: &str) -> String {
    format!(
        r#"//@version=2
// Study: {name} ({identifier})
// @input: len | int | 20 | Length | min=2 | max=200 | group=Calculation
// @output: value | {name} | line | linewidth=2
indicator!("{name}", shorttitle = "HL2", overlay = true, calc_mode = "every_tick");

pub fn run(ctx: &mut super::Ctx<'_>) {{
    let len = (ctx.int("len", 20) as usize).clamp(2, 200);
    let hl2 = ctx.hl2();
    let smooth = super::ta::ema(&hl2, len);
    let bull = super::Color::rgb(34, 197, 94);
    let bear = super::Color::rgb(239, 68, 68);
    for i in 0..ctx.len() {{
        let val = if smooth[i].is_finite() {{ smooth[i] }} else {{ hl2[i] }};
        ctx.plot(0, i, val);
        let prev = if i > 0 {{ val.min(hl2[i - 1]) }} else {{ val }};
        ctx.plot_color(0, i, if val >= prev {{ bull }} else {{ bear }});
    }}
}}
"#
    )
}

fn stateful_recursive_source(identifier: &str, name: &str) -> String {
    format!(
        r#"//@version=2
// Study: {name} ({identifier})
// @input: period | int | 14 | ATR Length | min=2 | max=100 | group=SuperTrend
// @input: factor | float | 3.0 | Multiplier | min=0.5 | max=10.0 | step=0.5 | group=SuperTrend
// @output: value | {name} | line | linewidth=2
indicator!("{name}", shorttitle = "ST", overlay = true, calc_mode = "every_tick");

pub fn run(ctx: &mut super::Ctx<'_>) {{
    let period = (ctx.int("period", 14) as usize).clamp(2, 100);
    let factor = ctx.float("factor", 3.0).max(0.5);
    let (st, dir) = super::ta::supertrend(ctx.high(), ctx.low(), ctx.close(), factor, period);
    let bull = super::Color::rgb(16, 185, 129);
    let bear = super::Color::rgb(244, 63, 94);
    for i in 0..ctx.len() {{
        let v = if st[i].is_finite() {{ st[i] }} else {{ ctx.close()[i] }};
        ctx.plot(0, i, v);
        ctx.plot_color(0, i, if dir[i] < 0.0 {{ bull }} else {{ bear }});
    }}
}}
"#
    )
}

fn multi_timeframe_source(identifier: &str, name: &str) -> String {
    format!(
        r#"//@version=2
// Study: {name} ({identifier})
// @request_tf: htf | 15m | confirmed | carry
// @input: len | int | 20 | HTF EMA Length | min=2 | max=200 | group=MTF
// @output: value | HTF Trend | stepline | linewidth=2
indicator!("{name}", shorttitle = "MTF", overlay = true, calc_mode = "every_tick");

pub fn run(ctx: &mut super::Ctx<'_>) {{
    let len = (ctx.int("len", 20) as usize).clamp(2, 200);
    let htf_ema = ctx.security(0, |htf| super::ta::ema(htf.close(), len));
    let fallback = super::ta::ema(ctx.close(), len);
    for i in 0..ctx.len() {{
        let v = htf_ema.get(i).copied().unwrap_or(f64::NAN);
        ctx.plot(0, i, if v.is_finite() {{ v }} else {{ fallback[i] }});
    }}
}}
"#
    )
}

fn donchian_midline_source(identifier: &str, name: &str) -> String {
    format!(
        r#"//@version=2
// Study: {name} ({identifier})
// @input: lookback | int | 20 | Channel Length | min=5 | max=200 | group=Structure
// @output: value | Midline | line | linewidth=2
indicator!("{name}", shorttitle = "HUD", overlay = true, calc_mode = "every_tick");

pub fn run(ctx: &mut super::Ctx<'_>) {{
    let lookback = (ctx.int("lookback", 20) as usize).clamp(2, 200);
    let (upper, mid, lower) = super::ta::dc(ctx.high(), ctx.low(), lookback);
    for i in 0..ctx.len() {{
        ctx.plot(0, i, mid[i]);
    }}
    let last = ctx.last_bar();
    if upper[last].is_finite() && lower[last].is_finite() {{
        let x1 = last.saturating_sub(lookback) as f64;
        let x2 = last as f64;
        super::BoxZone::new(x1, upper[last], x2, lower[last])
            .id("active_range")
            .border(super::Color::rgba(56, 189, 248, 200), 1, super::LINE_DASHED)
            .fill(super::Color::rgba(56, 189, 248, 28))
            .text("RANGE", super::Color::rgb(226, 232, 240))
            .draw();
        let mut hud = super::Table::new(super::TABLE_TOP_RIGHT, 2, 3);
        hud.header(0, "METRIC");
        hud.header(1, "VALUE");
        hud.cell(0, 1, "Symbol", super::ALIGN_LEFT);
        hud.cell(1, 1, &super::syminfo::ticker(), super::ALIGN_RIGHT);
        hud.cell(0, 2, "Midline", super::ALIGN_LEFT);
        hud.cell(1, 2, &format!("{{:.2}}", mid[last]), super::ALIGN_RIGHT);
    }}
}}
"#
    )
}

fn breakout_alert_source(identifier: &str, name: &str) -> String {
    format!(
        r#"//@version=2
// Study: {name} ({identifier})
// @input: lookback | int | 10 | Breakout Lookback | min=2 | max=100 | group=Signals
// @output: value | Breakout Level | stepline | linewidth=2
indicator!("{name}", shorttitle = "BRK", overlay = true, calc_mode = "bar_close");

pub fn run(ctx: &mut super::Ctx<'_>) {{
    let lookback = (ctx.int("lookback", 10) as usize).clamp(2, 100);
    let hh = super::ta::highest(ctx.high(), lookback);
    let close = ctx.close();
    for i in 0..ctx.len() {{
        if i == 0 || !hh[i - 1].is_finite() {{
            ctx.plot(0, i, f64::NAN);
            continue;
        }}
        let level = hh[i - 1];
        ctx.plot(0, i, level);
        if close[i] > level && close[i - 1] <= level {{
            super::Label::below_bar(i, "BRK")
                .shape(super::LABEL_TRIANGLE_UP)
                .color(super::Color::rgb(34, 197, 94), super::Color::rgb(255, 255, 255))
                .draw();
            if i == ctx.last_bar() {{
                ctx.alert("breakout_up", &format!("Breakout above {{level:.2}}"), super::ALERT_ONCE_PER_BAR_CLOSE);
            }}
        }}
    }}
}}
"#
    )
}

fn large_trades_source(identifier: &str, name: &str) -> String {
    format!(
        r#"//@version=2
// Study: {name} ({identifier})
// @require: tape
// @input: min_vol | float | 25.0 | Min Volume | min=0.1 | max=1000000.0 | group=Filter
// @input: show_text | bool | true | Show Volume | group=Display
// @output: volume | {name} | line | linewidth=1
indicator!("{name}", shorttitle = "LT", overlay = true, calc_mode = "every_tick");

pub fn run(ctx: &mut super::Ctx<'_>) {{
    let min_vol = ctx.float("min_vol", 25.0).max(0.1);
    let show_text = ctx.bool("show_text", true);
    let n = ctx.len();
    for i in 0..n {{
        ctx.plot(0, i, f64::NAN);
    }}
    let times = ctx.time();
    let count = super::tape::len();
    let bull = super::theme::bull().with_alpha(170);
    let bear = super::theme::bear().with_alpha(170);
    for idx in 0..count {{
        let qty = super::tape::qty(idx);
        if !qty.is_finite() || qty < min_vol {{
            continue;
        }}
        let price = super::tape::price(idx);
        let t_ms = super::tape::time_ms(idx);
        let bar_idx = times
            .partition_point(|&bar_ms| bar_ms <= t_ms)
            .saturating_sub(1);
        let radius = (8.0_f64 + (qty / min_vol).sqrt() * 4.0).clamp(8.0, 32.0);
        let color = if super::tape::side(idx) >= 0.0 {{ bull }} else {{ bear }};
        let mut circle = super::Circle::at(bar_idx as f64, price, radius)
            .fill(color)
            .stroke(color.with_alpha(235), 2)
            .text_overflow(super::OVERFLOW_HIDE)
            .text_auto_contrast(true);
        if show_text {{
            circle = circle.text(format!("{{qty:.0}}"));
        }}
        circle.draw();
    }}
}}
"#
    )
}

impl StudyProjectTemplate {
    /// Returns the required capabilities and starter Rust source for this template.
    #[must_use]
    pub fn scaffold(self, identifier: &str, name: &str) -> (StudyProjectManifest, String) {
        let mut manifest = StudyProjectManifest::new(identifier, name);
        let source = match self {
            Self::StatelessOverlay => stateless_overlay_source(identifier, name),
            Self::StatefulRecursive => stateful_recursive_source(identifier, name),
            Self::MultiTimeframe => {
                manifest
                    .capabilities
                    .insert(StudyProjectCapability::MultiContextRequests);
                multi_timeframe_source(identifier, name)
            }
            Self::DrawingTableDashboard => {
                manifest
                    .capabilities
                    .insert(StudyProjectCapability::SemanticScene);
                donchian_midline_source(identifier, name)
            }
            Self::AlertStudy => {
                manifest
                    .capabilities
                    .insert(StudyProjectCapability::StudyAlerts);
                breakout_alert_source(identifier, name)
            }
            Self::LargeTrades => {
                manifest
                    .capabilities
                    .insert(StudyProjectCapability::SemanticScene);
                large_trades_source(identifier, name)
            }
        };
        (manifest, source)
    }
}

/// One user-authored Rust study project held by the Study Editor library.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StudyProject {
    pub manifest: StudyProjectManifest,
    pub source: String,
    /// Last-known-good source preserved across failed edits/builds so Revert always works.
    pub last_good_source: Option<String>,
    /// Bounded diagnostics from the latest build or validation attempt.
    pub diagnostics: Vec<StudyDiagnostic>,
}

/// Errors returned by [`StudyProjectLibrary`] mutations.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum StudyProjectLibraryError {
    LibraryFull { maximum: usize },
    DuplicateIdentifier(String),
    UnknownProject(String),
    NoLastGoodBuild(String),
    Validation(StudyProjectValidationError),
}

impl From<StudyProjectValidationError> for StudyProjectLibraryError {
    fn from(error: StudyProjectValidationError) -> Self {
        Self::Validation(error)
    }
}

/// Bounded in-memory owner of user-authored Rust study projects for the Study Editor.
///
/// Capacity is capped at [`MAXIMUM_USER_STUDY_PROJECTS`]; creating past the cap is refused
/// rather than silently evicting a user's study.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct StudyProjectLibrary {
    projects: BTreeMap<String, StudyProject>,
}

impl StudyProjectLibrary {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            projects: BTreeMap::new(),
        }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.projects.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.projects.is_empty()
    }

    #[must_use]
    pub fn get(&self, identifier: &str) -> Option<&StudyProject> {
        self.projects.get(identifier)
    }

    pub fn iter(&self) -> impl Iterator<Item = &StudyProject> {
        self.projects.values()
    }

    /// Creates a new project from a starter template without evicting existing projects.
    ///
    /// # Errors
    /// Returns an error if the library is full, `identifier` already exists, or validation fails.
    pub fn create_from_template(
        &mut self,
        identifier: &str,
        name: &str,
        template: StudyProjectTemplate,
    ) -> Result<&StudyProject, StudyProjectLibraryError> {
        if self.projects.len() >= MAXIMUM_USER_STUDY_PROJECTS {
            return Err(StudyProjectLibraryError::LibraryFull {
                maximum: MAXIMUM_USER_STUDY_PROJECTS,
            });
        }
        if self.projects.contains_key(identifier) {
            return Err(StudyProjectLibraryError::DuplicateIdentifier(
                identifier.to_string(),
            ));
        }
        let (manifest, source) = template.scaffold(identifier, name);
        manifest.validate()?;
        validate_study_source(&source)?;
        let key = manifest.identifier.clone();
        Ok(self.projects.entry(key).or_insert(StudyProject {
            manifest,
            source,
            last_good_source: None,
            diagnostics: Vec::new(),
        }))
    }

    /// Inserts an already-persisted project into the library without resetting its manifest
    /// fields (`short_title`, `script_version`, `kind`, `favorite`, `implementation_revision`,
    /// `capabilities`, `last_good_*` digests).
    ///
    /// # Errors
    /// Returns an error if the library is full, `identifier` already exists, or validation fails.
    pub fn insert_loaded(&mut self, project: StudyProject) -> Result<(), StudyProjectLibraryError> {
        if self.projects.len() >= MAXIMUM_USER_STUDY_PROJECTS {
            return Err(StudyProjectLibraryError::LibraryFull {
                maximum: MAXIMUM_USER_STUDY_PROJECTS,
            });
        }
        if self.projects.contains_key(&project.manifest.identifier) {
            return Err(StudyProjectLibraryError::DuplicateIdentifier(
                project.manifest.identifier,
            ));
        }
        project.manifest.validate()?;
        validate_study_source(&project.source)?;
        if let Some(last_good) = &project.last_good_source {
            validate_study_source(last_good)?;
        }
        let key = project.manifest.identifier.clone();
        self.projects.insert(key, project);
        Ok(())
    }

    /// Replaces an existing project in place (or inserts it if absent and within capacity).
    ///
    /// # Errors
    /// Returns an error if validation fails or inserting a new project would exceed capacity.
    pub fn replace_loaded(
        &mut self,
        project: StudyProject,
    ) -> Result<(), StudyProjectLibraryError> {
        project.manifest.validate()?;
        validate_study_source(&project.source)?;
        if let Some(last_good) = &project.last_good_source {
            validate_study_source(last_good)?;
        }
        let key = project.manifest.identifier.clone();
        if !self.projects.contains_key(&key) && self.projects.len() >= MAXIMUM_USER_STUDY_PROJECTS {
            return Err(StudyProjectLibraryError::LibraryFull {
                maximum: MAXIMUM_USER_STUDY_PROJECTS,
            });
        }
        self.projects.insert(key, project);
        Ok(())
    }

    /// Replaces the editable source text while preserving `last_good_source`.
    ///
    /// # Errors
    /// Returns an error if the project does not exist or the source exceeds bounds.
    pub fn update_source(
        &mut self,
        identifier: &str,
        source: String,
    ) -> Result<(), StudyProjectLibraryError> {
        validate_study_source(&source)?;
        let project = self
            .projects
            .get_mut(identifier)
            .ok_or_else(|| StudyProjectLibraryError::UnknownProject(identifier.to_string()))?;
        project.source = source;
        Ok(())
    }

    /// Updates code-declared presentation metadata fields (`name`, `short_title`,
    /// `script_version`, `kind`) on an existing project while preserving `favorite`,
    /// `implementation_revision`, `last_good_source`, and digest metadata.
    ///
    /// # Errors
    /// Returns an error if the project does not exist or the resulting manifest is invalid.
    pub fn sync_manifest_metadata(
        &mut self,
        identifier: &str,
        declared_title: Option<String>,
        short_title: Option<String>,
        script_version: u32,
        kind: StudyScriptKind,
    ) -> Result<(), StudyProjectLibraryError> {
        let project = self
            .projects
            .get_mut(identifier)
            .ok_or_else(|| StudyProjectLibraryError::UnknownProject(identifier.to_string()))?;
        let mut candidate = project.manifest.clone();
        if let Some(title) = declared_title
            && !title.is_empty()
        {
            candidate.name = title;
        }
        candidate.short_title = short_title;
        candidate.script_version = script_version;
        candidate.kind = kind;
        candidate.validate()?;
        project.manifest = candidate;
        Ok(())
    }

    /// Records a successful build, advancing `last_good_source`, `implementation_revision`, and
    /// digest metadata.
    ///
    /// # Errors
    /// Returns an error if the project does not exist or digests are malformed.
    pub fn record_build_success(
        &mut self,
        identifier: &str,
        source_sha256: String,
        artifact_sha256: String,
    ) -> Result<(), StudyProjectLibraryError> {
        let project = self
            .projects
            .get_mut(identifier)
            .ok_or_else(|| StudyProjectLibraryError::UnknownProject(identifier.to_string()))?;
        let mut candidate = project.manifest.clone();
        candidate.implementation_revision = candidate.implementation_revision.saturating_add(1);
        candidate.last_good_source_sha256 = Some(source_sha256);
        candidate.last_good_artifact_sha256 = Some(artifact_sha256);
        candidate.validate()?;
        project.manifest = candidate;
        project.last_good_source = Some(project.source.clone());
        project.diagnostics.clear();
        Ok(())
    }

    /// Records bounded diagnostics from a failed build without overwriting `last_good_source`.
    ///
    /// # Errors
    /// Returns an error if the project does not exist.
    pub fn record_build_failure(
        &mut self,
        identifier: &str,
        mut diagnostics: Vec<StudyDiagnostic>,
    ) -> Result<(), StudyProjectLibraryError> {
        let project = self
            .projects
            .get_mut(identifier)
            .ok_or_else(|| StudyProjectLibraryError::UnknownProject(identifier.to_string()))?;
        diagnostics.truncate(MAXIMUM_STUDY_DIAGNOSTICS);
        project.diagnostics = diagnostics;
        Ok(())
    }

    /// Reverts the editable source back to the last successfully built source.
    ///
    /// # Errors
    /// Returns an error if the project does not exist or has never built successfully.
    pub fn revert_to_last_good(
        &mut self,
        identifier: &str,
    ) -> Result<(), StudyProjectLibraryError> {
        let project = self
            .projects
            .get_mut(identifier)
            .ok_or_else(|| StudyProjectLibraryError::UnknownProject(identifier.to_string()))?;
        let good = project
            .last_good_source
            .clone()
            .ok_or_else(|| StudyProjectLibraryError::NoLastGoodBuild(identifier.to_string()))?;
        project.source = good;
        project.diagnostics.clear();
        Ok(())
    }

    /// Removes one project from the library.
    pub fn delete(&mut self, identifier: &str) -> bool {
        self.projects.remove(identifier).is_some()
    }

    /// Duplicates an existing project under a new validated identifier and display name.
    ///
    /// # Errors
    /// Returns [`StudyProjectLibraryError`] if the source project is missing, the target
    /// identifier is invalid or already exists, or the library is at capacity.
    pub fn duplicate(
        &mut self,
        source_id: &str,
        new_id: &str,
        new_name: &str,
    ) -> Result<&StudyProject, StudyProjectLibraryError> {
        if self.projects.contains_key(new_id) {
            return Err(StudyProjectLibraryError::DuplicateIdentifier(
                new_id.to_string(),
            ));
        }
        if self.projects.len() >= MAXIMUM_USER_STUDY_PROJECTS {
            return Err(StudyProjectLibraryError::LibraryFull {
                maximum: MAXIMUM_USER_STUDY_PROJECTS,
            });
        }
        let source_project = self
            .projects
            .get(source_id)
            .ok_or_else(|| StudyProjectLibraryError::UnknownProject(source_id.to_string()))?
            .clone();
        let mut manifest = source_project.manifest;
        manifest.identifier = new_id.to_string();
        manifest.name = new_name.to_string();
        manifest.implementation_revision = 1;
        manifest.last_good_source_sha256 = None;
        manifest.last_good_artifact_sha256 = None;
        manifest.validate()?;
        let project = StudyProject {
            manifest,
            source: source_project.source,
            last_good_source: None,
            diagnostics: Vec::new(),
        };
        Ok(self.projects.entry(new_id.to_string()).or_insert(project))
    }

    /// Atomically renames an existing project to a new validated identifier and display name,
    /// preserving source, last-good snapshot, and diagnostics.
    ///
    /// # Errors
    /// Returns [`StudyProjectLibraryError`] if the project is missing, the new identifier is
    /// invalid, or another project already uses `new_id`.
    pub fn rename(
        &mut self,
        old_id: &str,
        new_id: &str,
        new_name: &str,
    ) -> Result<&StudyProject, StudyProjectLibraryError> {
        if old_id != new_id && self.projects.contains_key(new_id) {
            return Err(StudyProjectLibraryError::DuplicateIdentifier(
                new_id.to_string(),
            ));
        }
        let existing = self
            .projects
            .get(old_id)
            .ok_or_else(|| StudyProjectLibraryError::UnknownProject(old_id.to_string()))?;
        let mut candidate = existing.manifest.clone();
        candidate.identifier = new_id.to_string();
        candidate.name = new_name.to_string();
        candidate.validate()?;
        let mut project = self
            .projects
            .remove(old_id)
            .ok_or_else(|| StudyProjectLibraryError::UnknownProject(old_id.to_string()))?;
        project.manifest = candidate;
        Ok(self.projects.entry(new_id.to_string()).or_insert(project))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn templates_scaffold_valid_manifests_and_bounded_sources() {
        for template in [
            StudyProjectTemplate::StatelessOverlay,
            StudyProjectTemplate::StatefulRecursive,
            StudyProjectTemplate::MultiTimeframe,
            StudyProjectTemplate::DrawingTableDashboard,
            StudyProjectTemplate::AlertStudy,
            StudyProjectTemplate::LargeTrades,
        ] {
            let (manifest, source) = template.scaffold("user.sample_study", "Sample Study");
            manifest.validate().expect("template manifest validates");
            validate_study_source(&source).expect("template source validates");
        }
    }

    #[test]
    fn manifest_rejects_reserved_builtin_prefix_and_bad_digests() {
        let reserved = StudyProjectManifest::new("builtin.custom", "Reserved");
        assert_eq!(
            reserved.validate(),
            Err(StudyProjectValidationError::ReservedIdentifier)
        );

        let mut bad_digest = StudyProjectManifest::new("user.ok", "Good");
        bad_digest.last_good_source_sha256 = Some("not-a-sha256".to_string());
        assert_eq!(
            bad_digest.validate(),
            Err(StudyProjectValidationError::InvalidDigest)
        );
    }

    #[test]
    fn library_enforces_capacity_and_reverts_failed_edits_to_last_good_build() {
        let mut library = StudyProjectLibrary::new();
        library
            .create_from_template(
                "user.alpha",
                "Alpha",
                StudyProjectTemplate::StatelessOverlay,
            )
            .expect("creates project");
        let original_source = library.get("user.alpha").expect("alpha").source.clone();
        let digest = "a".repeat(64);
        library
            .record_build_success("user.alpha", digest.clone(), digest)
            .expect("records good build");
        library
            .update_source("user.alpha", "broken rust code".to_string())
            .expect("updates editable source");
        library
            .record_build_failure(
                "user.alpha",
                vec![StudyDiagnostic {
                    severity: StudyDiagnosticSeverity::Error,
                    line: 1,
                    column: 1,
                    code: Some("E0425".to_string()),
                    message: "expected item".to_string(),
                }],
            )
            .expect("records failure");
        let failed = library.get("user.alpha").expect("failed project");
        assert_eq!(failed.diagnostics.len(), 1);
        library
            .revert_to_last_good("user.alpha")
            .expect("reverts cleanly");
        let restored = library.get("user.alpha").expect("reverted project");
        assert_eq!(restored.source, original_source);
        assert_eq!(restored.diagnostics, Vec::<StudyDiagnostic>::new());

        library
            .duplicate("user.alpha", "user.beta", "Beta")
            .expect("duplicates cleanly");
        assert_eq!(library.len(), 2);
        let duplicate = library.get("user.beta").expect("duplicated project");
        assert_eq!(duplicate.source, original_source);
        assert!(duplicate.last_good_source.is_none());

        library
            .rename("user.beta", "user.gamma", "Gamma")
            .expect("renames cleanly");
        assert!(library.get("user.beta").is_none());
        assert_eq!(
            library
                .get("user.gamma")
                .expect("expected entry")
                .manifest
                .name,
            "Gamma"
        );
    }
}
