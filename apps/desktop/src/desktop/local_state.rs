use aeris_observability::diagnostic;
use aeris_platform_runtime::{
    DurableCandidate, DurableContainer, DurableFormat, DurableLoad, DurableSource,
};
use std::fs;
use std::path::{Path, PathBuf};

use super::workspace_migrations::{
    self, CURRENT_WORKSPACE_SCHEMA, raw_proto_document_schema, workspace_panes,
};

use aeris_contracts::{
    InstallProviderInstrument, PriceAlertCondition, PriceAlertFrequency, PriceAlertStatus,
    SeriesKey, WorkspaceChartAppearanceState, WorkspaceChartSettingsTemplateState,
    WorkspaceChartStudyState, WorkspaceDrawingTemplateState, WorkspaceDrawingToolDefaultState,
    WorkspaceIndicatorTemplateState, WorkspaceLayoutState, WorkspacePaneKind, WorkspacePaneState,
    WorkspaceSavedLayoutState, WorkspaceSplitAxis, WorkspaceState, WorkspaceStudyDependencyKind,
    WorkspaceStudyMarketStream, WorkspaceTabState, WorkspaceWatchlistEntryState,
    workspace_study_setting_state,
};
use aeris_market_data::ChartInterval;
use prost::Message as _;

#[cfg(test)]
const WORKSPACE_FILE: &str = "workspace-state.pb";
const LEGACY_WORKSPACE_FILE: &str = "workspace-state.frame";
const MAXIMUM_WORKSPACE_FILE_BYTES: usize = 12 * 1_048_576;
const MAXIMUM_CHART_COLOR_BYTES: usize = 64;
pub(super) const MAXIMUM_CHART_SETTINGS_TEMPLATES: usize = 32;
pub(super) const MAXIMUM_CHART_SETTINGS_TEMPLATE_NAME_BYTES: usize = 64;
pub(super) const MAXIMUM_INDICATOR_TEMPLATES: usize = 32;
pub(super) const MAXIMUM_WATCHLIST_ENTRIES: usize = 64;
/// Fewer than Aeris Charts accepts, so the largest templates cannot crowd the workspace file.
pub(super) const MAXIMUM_DRAWING_TEMPLATES: usize = 64;
pub(super) const MAXIMUM_DRAWING_TEMPLATE_NAME_BYTES: usize = 64;

/// How the persisted workspace entered this session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum RestoreOutcome {
    /// No saved document existed; the fresh default is used.
    Fresh,
    /// The current primary document was used.
    Restored,
    /// The primary was rejected and an older durable copy was used instead.
    RestoredFromFallback { quarantined: Option<PathBuf> },
    /// A readable older document was upgraded in memory; the next save persists it.
    /// `from` is 0 for the legacy frame, otherwise the container schema it held.
    Migrated { from: u32 },
    /// A newer version wrote the document; the session opens defaults and never writes it.
    NewerVersion { found: u32 },
    /// Every saved candidate was rejected; the fresh default is used.
    Defaulted { reason: String },
}

impl RestoreOutcome {
    /// Whether a saved document, migrated or not, is the session's workspace.
    #[cfg(test)]
    pub(super) const fn restored(&self) -> bool {
        matches!(
            self,
            Self::Restored | Self::RestoredFromFallback { .. } | Self::Migrated { .. }
        )
    }
}

pub(super) struct RestoredWorkspace {
    pub workspace: WorkspaceState,
    pub outcome: RestoreOutcome,
}

pub(super) fn restore_workspace(path: &Path) -> RestoredWorkspace {
    restore_workspace_result(path).unwrap_or_else(|error| {
        diagnostic!("Aeris workspace restore skipped: {error}");
        RestoredWorkspace {
            workspace: default_workspace(),
            outcome: RestoreOutcome::Defaulted { reason: error },
        }
    })
}

#[cfg(test)]
pub(super) fn load_workspace(path: &Path) -> WorkspaceState {
    restore_workspace(path).workspace
}

/// A recovered file is authoritative even when it holds the same symbol as
/// the fresh default. Only a workspace with no readable saved file is fresh.
#[cfg(test)]
pub(super) fn load_workspace_with_origin(path: &Path) -> (WorkspaceState, bool) {
    let restored = restore_workspace(path);
    let from_file = restored.outcome.restored();
    (restored.workspace, from_file)
}

/// Dry run of the real load for the release activation readiness gate: the full
/// decode + migration chain + sanitize path runs exactly as startup would run it
/// (including the legacy chart-chrome fold), but nothing is written — no envelope
/// upgrade, no pre-migration copy, no quarantine. Unlike interactive startup the
/// result is fallible, so a document the chain cannot migrate fails readiness here
/// instead of at the first real load.
pub(super) fn load_workspace_for_readiness(path: &Path) -> Result<WorkspaceState, String> {
    let load = workspace_container(path).inspect(decode_workspace_candidate);
    report_workspace_rejections(&load);
    if let Some(newer) = &load.newer_version {
        return Err(format!(
            "workspace schema version {} is newer than this build",
            newer.schema_version
        ));
    }
    if let Some(((workspace, from), _)) = load.restored {
        return Ok(migrate_restored_workspace(workspace, from, path));
    }
    let legacy = path.with_file_name(LEGACY_WORKSPACE_FILE);
    if legacy.is_file() {
        load_legacy_workspace_from_path(&legacy).map(|(workspace, _)| workspace)
    } else if load.rejected.is_empty() {
        Ok(default_workspace())
    } else {
        Err(workspace_rejection_summary(&load))
    }
}

fn restore_workspace_result(path: &Path) -> Result<RestoredWorkspace, String> {
    let load = workspace_container(path).load(decode_workspace_candidate);
    report_workspace_rejections(&load);
    if let Some(newer) = &load.newer_version {
        return Ok(RestoredWorkspace {
            workspace: default_workspace(),
            outcome: RestoreOutcome::NewerVersion {
                found: newer.schema_version,
            },
        });
    }
    if let Some(((workspace, from), source)) = load.restored {
        let workspace = migrate_restored_workspace(workspace, from, path);
        let outcome = match source {
            DurableSource::Primary if from == CURRENT_WORKSPACE_SCHEMA => RestoreOutcome::Restored,
            DurableSource::Primary => RestoreOutcome::Migrated { from },
            DurableSource::Staged(_) | DurableSource::Backup => {
                // Without a rewrite the primary stays missing until the user's next edit, and
                // every launch until then restores the fallback again and repeats its notice.
                if let Err(error) = save_workspace_to_path(&workspace, path) {
                    diagnostic!("Aeris workspace recovered copy could not be persisted: {error}");
                }
                RestoreOutcome::RestoredFromFallback {
                    quarantined: load
                        .rejected
                        .iter()
                        .find_map(|rejection| rejection.quarantined_as.clone()),
                }
            }
        };
        return Ok(RestoredWorkspace { workspace, outcome });
    }
    let legacy = path.with_file_name(LEGACY_WORKSPACE_FILE);
    if !legacy.is_file() {
        return if load.rejected.is_empty() {
            Ok(RestoredWorkspace {
                workspace: default_workspace(),
                outcome: RestoreOutcome::Fresh,
            })
        } else {
            Err(workspace_rejection_summary(&load))
        };
    }
    let (workspace, raw_payload) = load_legacy_workspace_from_path(&legacy)?;
    // The raw frame payload is preserved before the first current-schema write; the frame
    // file itself stays for manual recovery.
    preserve_pre_migration_copy(path, &raw_payload);
    if let Err(error) = save_workspace_to_path(&workspace, path) {
        diagnostic!("Aeris workspace migration could not persist the current format: {error}");
    }
    Ok(RestoredWorkspace {
        workspace,
        outcome: RestoreOutcome::Migrated { from: 0 },
    })
}

/// The primary's payload when it predates the current schema: a released bare payload or an
/// older envelope. A current-schema primary has no pre-migration bytes to keep.
fn pre_migration_payload(candidate: DurableCandidate<'_>) -> Option<Vec<u8>> {
    match candidate.format {
        DurableFormat::Envelope { schema_version }
            if schema_version >= CURRENT_WORKSPACE_SCHEMA =>
        {
            None
        }
        DurableFormat::Envelope { .. } | DurableFormat::Legacy => Some(candidate.payload.to_vec()),
    }
}

/// One copy of the bytes a migration started from, kept next to the workspace file; a copy
/// failure never blocks the migration.
fn preserve_pre_migration_copy(path: &Path, bytes: &[u8]) {
    let copy = path.with_file_name(format!(
        "{}.pre-v3",
        path.file_name().unwrap_or_default().to_string_lossy()
    ));
    if copy.exists() {
        return;
    }
    if let Err(error) = fs::write(&copy, bytes) {
        diagnostic!("Aeris workspace pre-migration copy could not be written: {error}");
    }
}

fn read_bounded(path: &Path) -> Result<Vec<u8>, String> {
    let metadata = fs::metadata(path).map_err(|error| error.to_string())?;
    let length = usize::try_from(metadata.len())
        .map_err(|_| "workspace file length exceeds platform capacity".to_string())?;
    if length == 0 || length > MAXIMUM_WORKSPACE_FILE_BYTES + 4 {
        return Err("workspace file exceeds the local persistence bound".to_string());
    }
    fs::read(path).map_err(|error| error.to_string())
}

fn workspace_container(path: &Path) -> DurableContainer {
    DurableContainer::new(
        path.to_path_buf(),
        MAXIMUM_WORKSPACE_FILE_BYTES,
        CURRENT_WORKSPACE_SCHEMA,
    )
}

/// A payload is one encoded `WorkspaceState` message at the envelope schema, or — for a bare
/// file from a released 1.x build — at its payload revision; the decode returns the document
/// as written and the schema it read, and the caller runs the migration chain (the chrome
/// fold needs the file path, which a candidate does not carry). The container fences a newer
/// schema before this decoder runs, so it never sees one.
fn decode_workspace_candidate(
    candidate: DurableCandidate<'_>,
) -> Result<(WorkspaceState, u32), String> {
    let from = match candidate.format {
        DurableFormat::Envelope { schema_version }
            if schema_version <= CURRENT_WORKSPACE_SCHEMA =>
        {
            schema_version
        }
        DurableFormat::Envelope { schema_version } => {
            return Err(format!(
                "workspace schema version {schema_version} is unsupported"
            ));
        }
        // A bare protobuf payload is what every released 1.x build wrote; its document schema
        // is the payload revision.
        DurableFormat::Legacy => 0,
    };
    let workspace = WorkspaceState::decode(candidate.payload).map_err(|error| error.to_string())?;
    let from = match candidate.format {
        DurableFormat::Legacy => raw_proto_document_schema(&workspace)?,
        DurableFormat::Envelope { .. } => from,
    };
    Ok((workspace, from))
}

/// The chain from the schema a document was read at, with the legacy chart-chrome payload
/// handed to the final step when the fold will run; the sanitize pass stays last.
fn migrate_restored_workspace(
    workspace: WorkspaceState,
    from: u32,
    workspace_path: &Path,
) -> WorkspaceState {
    let legacy_chrome = if workspace_migrations::folds_legacy_chart_chrome(from)
        && workspace.chart_chrome.is_none()
    {
        workspace_migrations::legacy_chart_chrome_payload(workspace_path)
    } else {
        None
    };
    restored_workspace(workspace_migrations::migrate_workspace(
        workspace,
        from,
        legacy_chrome.as_deref(),
    ))
}

fn report_workspace_rejections<T>(load: &DurableLoad<T>) {
    for rejection in &load.rejected {
        diagnostic!("Aeris workspace file rejected: {rejection}");
    }
    if let Some((_, source)) = &load.restored
        && *source != DurableSource::Primary
    {
        diagnostic!("Aeris workspace restored from {source:?}");
    }
    if let Some(newer) = &load.newer_version {
        diagnostic!(
            "Aeris workspace {} was written by a newer version (schema {}); this build reads up to schema {CURRENT_WORKSPACE_SCHEMA}",
            newer.path.display(),
            newer.schema_version
        );
    }
}

fn workspace_rejection_summary<T>(load: &DurableLoad<T>) -> String {
    load.rejected
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("; ")
}

/// The document schema 0 path: decode the frame, run the chain from 0, and return the raw
/// payload bytes so the caller can preserve them as the pre-migration copy.
fn load_legacy_workspace_from_path(path: &Path) -> Result<(WorkspaceState, Vec<u8>), String> {
    let bytes = read_bounded(path)?;
    let workspace =
        workspace_migrations::migrate_legacy_frame(&bytes, MAXIMUM_WORKSPACE_FILE_BYTES)?;
    let migrated = migrate_restored_workspace(workspace, 0, path);
    Ok((migrated, bytes[4..].to_vec()))
}

pub(super) fn save_workspace(workspace: &WorkspaceState, path: &Path) -> Result<(), String> {
    save_workspace_to_path(workspace, path)
}

fn save_workspace_to_path(workspace: &WorkspaceState, path: &Path) -> Result<(), String> {
    let workspace = sanitize_workspace(workspace.clone());
    let bytes = workspace.encode_to_vec();
    if bytes.is_empty() || bytes.len() > MAXIMUM_WORKSPACE_FILE_BYTES {
        return Err("workspace file exceeds the local persistence bound".to_string());
    }
    // Every successful write is at the current schema, so the first one over an older
    // primary preserves a copy of its pre-migration payload next to the workspace file.
    let container = workspace_container(path);
    if let DurableLoad {
        restored: Some((Some(payload), DurableSource::Primary)),
        ..
    } = container
        .inspect(|candidate| Ok::<_, std::convert::Infallible>(pre_migration_payload(candidate)))
    {
        preserve_pre_migration_copy(path, &payload);
    }
    container
        .write(CURRENT_WORKSPACE_SCHEMA, &bytes)
        .map_err(|error| error.to_string())
}

#[cfg(test)]
pub(super) fn load_workspace_fixture(path: &Path) -> Result<WorkspaceState, String> {
    let load = workspace_container(path).inspect(decode_workspace_candidate);
    match load.restored {
        Some(((workspace, from), _)) => Ok(migrate_restored_workspace(workspace, from, path)),
        None if load.rejected.is_empty() => Err("workspace fixture is unavailable".to_string()),
        None => Err(workspace_rejection_summary(&load)),
    }
}

#[cfg(test)]
pub(super) fn save_workspace_fixture(
    workspace: &WorkspaceState,
    path: &Path,
) -> Result<(), String> {
    save_workspace_to_path(workspace, path)
}

pub(super) fn default_workspace() -> WorkspaceState {
    let pane = WorkspacePaneState {
        pane_id: 1,
        consumer_id: 1,
        kind: WorkspacePaneKind::Chart as i32,
        instrument: None,
        series: None,
        viewport_start_unix_nanos: None,
        viewport_end_unix_nanos: None,
        size_basis_points: 10_000,
        generation: 1,
        chart: None,
        side_panel_visibility: 0,
        side_panel_width: 400,
        side_panel_split_basis_points: 5_000,
        interval: ChartInterval::Minute1.label().to_string(),
        order_book: None,
    };
    let tab = WorkspaceTabState {
        workspace_id: 1,
        label: super::layout_library::untitled_layout_name().to_string(),
        split_axis: WorkspaceSplitAxis::Horizontal as i32,
        panes: vec![pane],
        active_pane_id: 1,
        generation: 1,
        layout: Some(WorkspaceLayoutState {
            pane_id: 1,
            split_axis: WorkspaceSplitAxis::Horizontal as i32,
            ratio_basis_points: 10_000,
            first: None,
            second: None,
        }),
        saved_layout_id: 1,
        chart_sync: Some(0),
    };
    let saved_layout = WorkspaceSavedLayoutState {
        layout_id: 1,
        name: tab.label.clone(),
        autosave: true,
        saved_at_unix_ms: 0,
        last_opened_unix_ms: 0,
        tab: Some(super::layout_library::normalized_layout_tab(&tab)),
        instrument_drawings: Vec::new(),
    };
    WorkspaceState {
        provider: String::new(),
        market: String::new(),
        interval_seconds: 60,
        watchlist: Vec::new(),
        workspace_revision: 1,
        schema_revision: CURRENT_WORKSPACE_SCHEMA,
        layout_generation: 1,
        active_workspace_id: 1,
        workspace_tabs: vec![tab],
        chart_settings_templates: Vec::new(),
        default_chart_settings: None,
        watchlist_entries: Vec::new(),
        drawing_templates: Vec::new(),
        saved_layouts: vec![saved_layout],
        chart_chrome: None,
        screener_scans: Vec::new(),
        indicator_templates: Vec::new(),
        market_recording: None,
        drawing_tool_defaults: Vec::new(),
    }
}

#[cfg(test)]
pub(super) fn fixture_workspace() -> WorkspaceState {
    let mut workspace = default_workspace();
    let instrument = aeris_desktop::test_support::fixture_public_crypto();
    workspace.provider = instrument.provider.clone();
    workspace.market = instrument.display_symbol.clone();
    workspace.watchlist = vec![instrument.display_symbol.clone()];
    workspace.watchlist_entries = vec![WorkspaceWatchlistEntryState {
        instrument: Some(instrument.clone()),
        flag_color: String::new(),
    }];
    workspace.workspace_tabs[0].panes[0].instrument = Some(instrument.clone());
    workspace.saved_layouts[0]
        .tab
        .as_mut()
        .expect("saved tab")
        .panes[0]
        .instrument = Some(instrument);
    workspace
}

fn sanitize_side_panels(pane: &mut WorkspacePaneState) {
    pane.side_panel_visibility &= u32::from(super::SidePanelVisibility::PERSISTED);
    if pane.side_panel_width != 0 {
        pane.side_panel_width = pane.side_panel_width.clamp(360, 480);
    }
    if pane.side_panel_split_basis_points != 0 {
        pane.side_panel_split_basis_points = pane.side_panel_split_basis_points.clamp(500, 9_500);
    }
}

pub(super) fn sanitize_workspace(mut workspace: WorkspaceState) -> WorkspaceState {
    if workspace.workspace_tabs.is_empty() {
        return default_workspace();
    }
    // Provider session/selection generations fence one live runtime process.
    // They are not durable instrument identity. Persisting a generation > 1
    // across the desktop's in-process runtime restart can make that old value
    // authoritative before the new provider session starts at generation 1,
    // causing every real provider event and freshly resolved selection to be
    // rejected as stale. Rebase every durable instrument copy to the initial
    // process generation while preserving its stable provider/instrument route.
    for pane in workspace_panes(&mut workspace) {
        if let Some(instrument) = pane.instrument.as_mut() {
            rebase_durable_instrument(instrument);
        }
    }
    let mut template_names = std::collections::BTreeSet::new();
    workspace.chart_settings_templates.retain(|template| {
        valid_chart_settings_template(template)
            && template_names.insert(template.name.to_ascii_lowercase())
    });
    workspace
        .chart_settings_templates
        .truncate(MAXIMUM_CHART_SETTINGS_TEMPLATES);
    let mut drawing_template_names = std::collections::BTreeSet::new();
    workspace.drawing_templates.retain(|template| {
        valid_drawing_template(template)
            && drawing_template_names.insert((
                template.kind.clone(),
                template.name.trim().to_ascii_lowercase(),
            ))
    });
    workspace
        .drawing_templates
        .truncate(MAXIMUM_DRAWING_TEMPLATES);
    let mut drawing_default_kinds = std::collections::BTreeSet::new();
    workspace.drawing_tool_defaults.retain(|entry| {
        valid_drawing_tool_default(entry) && drawing_default_kinds.insert(entry.kind.clone())
    });
    workspace
        .drawing_tool_defaults
        .truncate(MAXIMUM_DRAWING_TOOL_DEFAULTS);
    sanitize_indicator_templates(&mut workspace.indicator_templates);
    // Aeris Charts owns the canonical style defaults. Retire the legacy host-side
    // default template so reset cannot be overwritten after the engine API runs.
    workspace.default_chart_settings = None;
    sanitize_watchlist(&mut workspace);
    workspace.screener_scans = super::saved_scans::sanitize_saved_scans(&workspace.screener_scans);
    workspace.market_recording = super::market_recording::MarketRecordingChoice::from_workspace(
        workspace.market_recording.as_ref(),
    )
    .to_workspace();
    // The migration chain has already lifted the document to the current schema; keep the
    // revision stamp here as the invariant for paths that never pass through a file.
    workspace.schema_revision = workspace.schema_revision.max(CURRENT_WORKSPACE_SCHEMA);
    for pane in workspace_panes(&mut workspace) {
        sanitize_side_panels(pane);
        let Some(chart) = &mut pane.chart else {
            continue;
        };
        for alert in &mut chart.price_alerts {
            if let Some(instrument) = alert.instrument.as_mut() {
                rebase_durable_instrument(instrument);
            }
        }
        let mut ids = std::collections::BTreeSet::new();
        chart.price_alerts.retain(|alert| {
            !alert.id.is_empty()
                && alert.id.len() <= 128
                && ids.insert(alert.id.clone())
                && alert.instrument.as_ref().is_some_and(|instrument| {
                    !instrument.provider.is_empty()
                        && !instrument.instrument_id.is_empty()
                        && !instrument.entitlement_id.is_empty()
                        && instrument.price_scale <= 18
                })
                && PriceAlertCondition::try_from(alert.condition).is_ok()
                && PriceAlertFrequency::try_from(alert.frequency).is_ok()
                && PriceAlertStatus::try_from(alert.status).is_ok()
                && alert.price_scale_side <= 2
        });
        chart
            .price_alerts
            .truncate(aeris_market_runtime::MAXIMUM_PRICE_ALERTS_PER_CONSUMER);
        chart.studies = sanitize_studies(std::mem::take(&mut chart.studies));
        if chart
            .appearance
            .as_ref()
            .is_some_and(|appearance| !valid_chart_appearance(appearance))
        {
            chart.appearance = None;
        }
        if !valid_chart_time_zone(&chart.time_zone) {
            chart.time_zone.clear();
        }
        if chart.context_panel_tab > 4 {
            chart.context_panel_tab = 0;
        }
        if chart.context_panel_height != 0 {
            chart.context_panel_height = chart.context_panel_height.clamp(140, 640);
        }
    }
    let saved_layout_tabs = workspace
        .saved_layouts
        .iter_mut()
        .filter_map(|layout| layout.tab.as_mut());
    for tab in workspace.workspace_tabs.iter_mut().chain(saved_layout_tabs) {
        super::chart_sync::adopt_legacy_link_groups(tab);
    }
    super::layout_library::sanitize_saved_layouts(&mut workspace);
    workspace
}

/// A loaded workspace as the desktop restores it. Unlike `sanitize_workspace`, which also runs
/// on every save, this reopens each layout with autosave off at its last saved version.
fn restored_workspace(workspace: WorkspaceState) -> WorkspaceState {
    let mut workspace = sanitize_workspace(workspace);
    super::layout_library::reopen_saved_manual_layouts(&mut workspace);
    workspace
}

fn sanitize_watchlist(workspace: &mut WorkspaceState) {
    if workspace.watchlist_entries.is_empty() && !workspace.watchlist.is_empty() {
        workspace.watchlist_entries = workspace
            .workspace_tabs
            .iter()
            .flat_map(|tab| &tab.panes)
            .filter_map(|pane| pane.instrument.as_ref())
            .filter(|instrument| {
                workspace.watchlist.iter().any(|symbol| {
                    symbol.eq_ignore_ascii_case(&instrument.display_symbol)
                        || symbol.eq_ignore_ascii_case(&instrument.provider_symbol)
                })
            })
            .cloned()
            .map(|instrument| WorkspaceWatchlistEntryState {
                instrument: Some(instrument),
                flag_color: String::new(),
            })
            .collect();
    }
    for entry in &mut workspace.watchlist_entries {
        if let Some(instrument) = entry.instrument.as_mut() {
            rebase_durable_instrument(instrument);
        }
        entry.flag_color = super::normalize_hex_color(&entry.flag_color).unwrap_or_default();
    }
    let mut identities = std::collections::BTreeSet::new();
    workspace.watchlist_entries.retain(|entry| {
        entry.instrument.as_ref().is_some_and(|instrument| {
            valid_watchlist_instrument(instrument)
                && identities.insert((
                    instrument.provider.to_ascii_lowercase(),
                    instrument.instrument_id.clone(),
                ))
        })
    });
    workspace
        .watchlist_entries
        .truncate(MAXIMUM_WATCHLIST_ENTRIES);
    workspace.watchlist = workspace
        .watchlist_entries
        .iter()
        .filter_map(|entry| {
            entry
                .instrument
                .as_ref()
                .map(|instrument| instrument.display_symbol.clone())
        })
        .collect();
}

fn rebase_durable_instrument(instrument: &mut InstallProviderInstrument) {
    instrument.session_generation = 1;
    instrument.selection_generation = 1;
    if let Some(display) =
        aeris_market_providers::migrate_retained_provider_display_symbol(instrument)
    {
        instrument.display_symbol = display;
    }
}

fn valid_watchlist_instrument(instrument: &InstallProviderInstrument) -> bool {
    !instrument.provider.is_empty()
        && instrument.provider.len() <= 64
        && !instrument.instrument_id.is_empty()
        && instrument.instrument_id.len() <= 256
        && !instrument.provider_symbol.is_empty()
        && instrument.provider_symbol.len() <= 128
        && !instrument.display_symbol.is_empty()
        && instrument.display_symbol.len() <= 128
        && !instrument.entitlement_id.is_empty()
        && instrument.entitlement_id.len() <= 256
        && instrument.price_scale <= 18
        && instrument.quantity_scale <= 18
}

fn valid_chart_settings_template(template: &WorkspaceChartSettingsTemplateState) -> bool {
    valid_template_name(&template.name)
        && template.crosshair_mode <= 3
        && valid_chart_time_zone(&template.time_zone)
        && template
            .appearance
            .as_ref()
            .is_some_and(valid_chart_appearance)
}

/// Keeps the first template of each name, in any letter case, within the bound. A template's
/// invalid studies are dropped alone; its indicators are checked again when it is applied.
fn sanitize_indicator_templates(templates: &mut Vec<WorkspaceIndicatorTemplateState>) {
    let mut names = std::collections::BTreeSet::new();
    templates.retain(|template| {
        valid_template_name(&template.name) && names.insert(template.name.to_ascii_lowercase())
    });
    templates.truncate(MAXIMUM_INDICATOR_TEMPLATES);
    for template in templates {
        template
            .indicators
            .truncate(aeris_chart_integration::ChartIndicator::CATALOG_LEN);
        template.studies = sanitize_studies(std::mem::take(&mut template.studies));
    }
}

pub(super) fn valid_template_name(name: &str) -> bool {
    let trimmed = name.trim();
    !trimmed.is_empty()
        && trimmed.len() <= MAXIMUM_CHART_SETTINGS_TEMPLATE_NAME_BYTES
        && !name.chars().any(char::is_control)
}

/// Shape checks only; Aeris Charts validates the template document when it is applied.
fn valid_drawing_template(template: &WorkspaceDrawingTemplateState) -> bool {
    let name = template.name.trim();
    !name.is_empty()
        && name.len() <= MAXIMUM_DRAWING_TEMPLATE_NAME_BYTES
        && !template.name.chars().any(char::is_control)
        && aeris_chart_integration::ChartDrawingKind::from_name(&template.kind).is_some()
        && !template.template_json.is_empty()
        && template.template_json.len() <= aeris_chart_integration::MAX_DRAWING_TEMPLATE_BYTES
}

/// Bounded per-kind drawing tool defaults; Aeris Charts validates the options when arming.
pub(super) const MAXIMUM_DRAWING_TOOL_DEFAULTS: usize = 128;

fn valid_drawing_tool_default(entry: &WorkspaceDrawingToolDefaultState) -> bool {
    aeris_chart_integration::ChartDrawingKind::from_name(&entry.kind).is_some()
        && !entry.options_json.is_empty()
        && entry.options_json.len() <= aeris_chart_integration::MAX_DRAWING_TEMPLATE_BYTES
        && serde_json::from_str::<serde_json::Value>(&entry.options_json)
            .is_ok_and(|value| value.is_object())
}

fn valid_chart_time_zone(time_zone: &str) -> bool {
    time_zone.is_empty() || aeris_chart_integration::TRADINGVIEW_TIME_ZONES.contains(&time_zone)
}

fn valid_chart_appearance(appearance: &WorkspaceChartAppearanceState) -> bool {
    let color_is_valid = |value: &str| {
        !value.is_empty()
            && value.len() <= MAXIMUM_CHART_COLOR_BYTES
            && !value.chars().any(char::is_control)
    };
    [
        appearance.grid_color.as_str(),
        appearance.crosshair_color.as_str(),
        appearance.up_color.as_str(),
        appearance.down_color.as_str(),
        appearance.wick_up_color.as_str(),
        appearance.wick_down_color.as_str(),
        appearance.border_up_color.as_str(),
        appearance.border_down_color.as_str(),
        appearance.line_color.as_str(),
        appearance.area_top_color.as_str(),
        appearance.baseline_top_color.as_str(),
        appearance.baseline_bottom_color.as_str(),
    ]
    .into_iter()
    .all(color_is_valid)
        && [
            appearance.background_color.as_str(),
            appearance.text_color.as_str(),
            appearance.area_bottom_color.as_str(),
            appearance.axis_border_color.as_str(),
            appearance.axis_text_color.as_str(),
        ]
        .into_iter()
        .all(|value| value.is_empty() || color_is_valid(value))
        && appearance.grid_style <= 4
        && (1..=4).contains(&appearance.crosshair_width)
        && appearance.crosshair_style <= 4
        && (1..=4).contains(&appearance.line_width)
        && appearance.line_style <= 4
}

fn sanitize_studies(studies: Vec<WorkspaceChartStudyState>) -> Vec<WorkspaceChartStudyState> {
    let mut last_local_id = 0;
    let mut prior_outputs =
        std::collections::BTreeMap::<u64, std::collections::BTreeSet<String>>::new();
    let mut sanitized = Vec::with_capacity(studies.len());
    for mut study in studies {
        study.line_width = study
            .line_width
            .min(u32::from(aeris_chart_integration::MAXIMUM_STUDY_LINE_WIDTH));
        if !valid_study_output_colors(&study) {
            study.output_colors.clear();
        }
        if aeris_study_sdk::is_retired_builtin_study(&study.identifier)
            || !valid_study_header(&study, last_local_id)
            || !valid_study_settings(&study)
            || !valid_study_outputs(&study)
            || !valid_study_dependencies(&study, &prior_outputs)
        {
            continue;
        }
        last_local_id = study.local_id;
        prior_outputs.insert(
            study.local_id,
            study.output_identifiers.iter().cloned().collect(),
        );
        sanitized.push(study);
    }
    sanitized
}

fn valid_study_header(study: &WorkspaceChartStudyState, last_local_id: u64) -> bool {
    study.local_id > last_local_id
        && !study.identifier.is_empty()
        && study.identifier.len() <= aeris_market_runtime::study::MAXIMUM_STUDY_IDENTIFIER_BYTES
        && study.implementation_revision != 0
        && study.settings.len() <= aeris_market_runtime::study::MAXIMUM_STUDY_SETTINGS
        && study.dependencies.len()
            <= aeris_market_runtime::study::MAXIMUM_STUDY_DEPENDENCIES_PER_INSTANCE
        && study.output_identifiers.len()
            <= aeris_market_runtime::study::MAXIMUM_STUDY_OUTPUTS_PER_INSTANCE
}

fn valid_study_settings(study: &WorkspaceChartStudyState) -> bool {
    let mut identifiers = std::collections::BTreeSet::new();
    study.settings.iter().all(|setting| {
        !setting.identifier.is_empty()
            && setting.identifier.len()
                <= aeris_market_runtime::study::MAXIMUM_STUDY_SETTING_IDENTIFIER_BYTES
            && identifiers.insert(setting.identifier.as_str())
            && setting.value.as_ref().is_some_and(|value| match value {
                workspace_study_setting_state::Value::Boolean(_)
                | workspace_study_setting_state::Value::Integer(_)
                | workspace_study_setting_state::Value::Color(_)
                | workspace_study_setting_state::Value::Timestamp(_) => true,
                workspace_study_setting_state::Value::Decimal(value)
                | workspace_study_setting_state::Value::Price(value) => {
                    value.scale
                        <= u32::from(
                            aeris_market_runtime::study::MAXIMUM_STUDY_SETTING_DECIMAL_SCALE,
                        )
                }
                workspace_study_setting_state::Value::Text(value)
                | workspace_study_setting_state::Value::Choice(value) => {
                    value.len() <= aeris_market_runtime::study::MAXIMUM_STUDY_SETTING_TEXT_BYTES
                }
                workspace_study_setting_state::Value::Symbol(symbol) => {
                    (symbol.provider_id.is_empty() && symbol.instrument_id.is_empty())
                        || (!symbol.provider_id.trim().is_empty()
                            && symbol.provider_id.len()
                                <= aeris_market_runtime::study::MAXIMUM_STUDY_IDENTIFIER_BYTES
                            && !symbol.instrument_id.trim().is_empty()
                            && symbol.instrument_id.len()
                                <= aeris_market_runtime::study::MAXIMUM_STUDY_IDENTIFIER_BYTES)
                }
                workspace_study_setting_state::Value::Timeframe(tf) => {
                    aeris_market_runtime::study::StudyTimeframe::parse_label(&tf.interval).is_some()
                }
                workspace_study_setting_state::Value::Session(session) => {
                    session.start_minute < 1_440
                        && session.end_minute <= 1_440
                        && session.start_minute != session.end_minute
                        && session.time_zone.len()
                            <= aeris_market_runtime::study::MAXIMUM_STUDY_SETTING_IDENTIFIER_BYTES
                }
                workspace_study_setting_state::Value::Source(source) => {
                    (1..=8).contains(&source.kind)
                        || (source.kind == 9
                            && source.study_local_id > 0
                            && !source.output_identifier.trim().is_empty()
                            && source.output_identifier.len()
                                <= aeris_market_runtime::study::MAXIMUM_STUDY_IDENTIFIER_BYTES)
                }
            })
    })
}

fn valid_study_outputs(study: &WorkspaceChartStudyState) -> bool {
    if study.output_identifiers.is_empty() {
        return false;
    }
    let mut identifiers = std::collections::BTreeSet::new();
    study.output_identifiers.iter().all(|identifier| {
        !identifier.is_empty()
            && identifier.len() <= aeris_market_runtime::study::MAXIMUM_STUDY_IDENTIFIER_BYTES
            && identifiers.insert(identifier.as_str())
    })
}

/// Presentation only: a malformed list falls back to the chart's colors instead of dropping
/// the study.
fn valid_study_output_colors(study: &WorkspaceChartStudyState) -> bool {
    study.output_colors.len() <= study.output_identifiers.len()
        && study.output_colors.iter().all(|color| {
            color.len() <= MAXIMUM_CHART_COLOR_BYTES && !color.chars().any(char::is_control)
        })
}

fn valid_study_dependencies(
    study: &WorkspaceChartStudyState,
    prior_outputs: &std::collections::BTreeMap<u64, std::collections::BTreeSet<String>>,
) -> bool {
    study.dependencies.iter().all(|dependency| {
        let Ok(kind) = WorkspaceStudyDependencyKind::try_from(dependency.kind) else {
            return false;
        };
        match kind {
            WorkspaceStudyDependencyKind::CurrentChartSeries => {
                dependency.series.is_none()
                    && dependency.study_local_id == 0
                    && dependency.output_identifier.is_empty()
                    && valid_study_streams(&dependency.streams)
            }
            WorkspaceStudyDependencyKind::ExplicitSeries => {
                dependency.series.as_ref().is_some_and(valid_study_series)
                    && dependency.study_local_id == 0
                    && dependency.output_identifier.is_empty()
                    && valid_study_streams(&dependency.streams)
            }
            WorkspaceStudyDependencyKind::StudyOutput => {
                dependency.streams.is_empty()
                    && dependency.series.is_none()
                    && dependency.study_local_id != 0
                    && prior_outputs
                        .get(&dependency.study_local_id)
                        .is_some_and(|outputs| outputs.contains(&dependency.output_identifier))
            }
            WorkspaceStudyDependencyKind::Unspecified => false,
        }
    })
}

fn valid_study_streams(streams: &[i32]) -> bool {
    if streams.is_empty() {
        return false;
    }
    let mut distinct = std::collections::BTreeSet::new();
    streams.iter().all(|stream| {
        WorkspaceStudyMarketStream::try_from(*stream).is_ok_and(|stream| {
            stream != WorkspaceStudyMarketStream::Unspecified && distinct.insert(stream as i32)
        })
    })
}

fn valid_study_series(series: &SeriesKey) -> bool {
    !series.provider.is_empty()
        && !series.instrument_id.is_empty()
        && !series.entitlement_id.is_empty()
        && series.definition_revision != 0
        && aeris_market_runtime::legacy_series_period(series).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn default_workspace() -> WorkspaceState {
        super::fixture_workspace()
    }

    #[test]
    fn fresh_workspace_has_no_persisted_instrument_or_provider_identity() {
        let workspace = super::default_workspace();
        assert_eq!(workspace.workspace_tabs.len(), 1);
        assert_eq!(workspace.workspace_tabs[0].panes.len(), 1);
        assert!(workspace.workspace_tabs[0].panes[0].instrument.is_none());
        assert!(
            workspace.saved_layouts[0]
                .tab
                .as_ref()
                .expect("layout tab")
                .panes[0]
                .instrument
                .is_none()
        );
        assert_eq!(workspace.watchlist_entries.len(), 0);
        assert_eq!(workspace.provider, "");
    }
    use aeris_contracts::{
        WorkspaceBigTradesState, WorkspaceChartIndicatorState, WorkspaceChartLegendState,
        WorkspaceChartPaneHeightState, WorkspaceChartState, WorkspaceChartStudyState,
        WorkspaceCumulativeDeltaState, WorkspaceDeltaHistogramState,
        WorkspaceInstrumentDrawingsState, WorkspaceOrderBookDepthState,
        WorkspaceOrderFlowSettingsState, WorkspacePriceAlertState, WorkspacePriceAxisState,
        WorkspaceStudyDecimalState, WorkspaceStudyDependencyKind, WorkspaceStudyDependencyState,
        WorkspaceStudyMarketStream, WorkspaceStudySettingState, WorkspaceVolumeSettingsState,
        workspace_study_setting_state,
    };
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TEMPORARY_WORKSPACE: AtomicU64 = AtomicU64::new(0);

    fn temporary_workspace_path() -> PathBuf {
        let unique = format!(
            "aeris-workspace-state-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system clock is after epoch")
                .as_nanos(),
            NEXT_TEMPORARY_WORKSPACE.fetch_add(1, Ordering::Relaxed)
        );
        std::env::temp_dir().join(unique).join(WORKSPACE_FILE)
    }

    fn load_workspace_from_path(path: &Path) -> Result<WorkspaceState, String> {
        load_workspace_fixture(path)
    }

    #[test]
    fn concurrent_workspace_fixtures_never_share_a_persistence_root() {
        let paths = std::thread::scope(|scope| {
            let workers: Vec<_> = (0..16)
                .map(|_| {
                    scope.spawn(|| {
                        (0..128)
                            .map(|_| temporary_workspace_path())
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            workers
                .into_iter()
                .flat_map(|worker| worker.join().expect("fixture worker completes"))
                .collect::<Vec<_>>()
        });
        let unique: std::collections::HashSet<_> = paths.iter().collect();
        assert_eq!(
            unique.len(),
            paths.len(),
            "each test owns its workspace path"
        );
    }

    #[test]
    fn injected_workspace_paths_isolate_two_desktop_compositions() {
        let first = temporary_workspace_path();
        let second = temporary_workspace_path();
        let first_owner = aeris_desktop::chart_chrome::DesktopPersistence::new(
            first.parent().expect("first root").to_path_buf(),
        );
        let second_owner = aeris_desktop::chart_chrome::DesktopPersistence::new(
            second.parent().expect("second root").to_path_buf(),
        );
        let first_path = first_owner.workspace_path();
        let second_path = second_owner.workspace_path();
        assert_ne!(first_path, second_path);
        let revision = workspace_with_revision(41);
        save_workspace(&revision, &first_path).expect("first workspace saved");
        assert_eq!(load_workspace(&first_path).workspace_revision, 41);
        assert_ne!(load_workspace(&second_path).workspace_revision, 41);
        std::fs::remove_dir_all(first.parent().expect("first root")).expect("fixture root removed");
    }

    #[test]
    fn saved_default_symbol_is_restored_instead_of_treated_as_fresh() {
        let path = temporary_workspace_path();
        let (fresh, restored) = load_workspace_with_origin(&path);
        assert!(!restored);
        assert_eq!(fresh.workspace_tabs.len(), 1);
        save_workspace(&fresh, &path).expect("save provisional default");
        let (saved, restored) = load_workspace_with_origin(&path);
        assert!(restored, "an existing BTC workspace is not a fresh default");
        assert_eq!(
            saved.workspace_tabs[0].panes[0].instrument,
            fresh.workspace_tabs[0].panes[0].instrument
        );
        std::fs::remove_dir_all(path.parent().expect("fixture root"))
            .expect("fixture root removed");
    }

    fn workspace_with_revision(revision: u64) -> WorkspaceState {
        let mut workspace = default_workspace();
        workspace.workspace_revision = revision;
        workspace.layout_generation = revision;
        workspace
    }

    fn write_workspace_artifact(path: &Path, workspace: &WorkspaceState) {
        let parent = path.parent().expect("workspace artifact parent");
        std::fs::create_dir_all(parent).expect("workspace artifact directory");
        // A released 1.x artifact is the bare payload at the payload revision those builds
        // wrote; this build writes the envelope instead.
        let mut artifact = sanitize_workspace(workspace.clone());
        artifact.schema_revision = 2;
        std::fs::write(path, artifact.encode_to_vec()).expect("workspace artifact writes");
    }

    fn price_alert(instrument: InstallProviderInstrument) -> WorkspacePriceAlertState {
        WorkspacePriceAlertState {
            id: "alert-1".to_string(),
            instrument: Some(instrument),
            price: 350_000_000_000,
            pane_index: 0,
            price_scale_side: 0,
            condition: PriceAlertCondition::CrossingUp as i32,
            frequency: PriceAlertFrequency::OnlyOnce as i32,
            status: PriceAlertStatus::Active as i32,
            created_at_unix_nanos: 42,
            triggered_at_unix_nanos: 0,
        }
    }

    fn persisted_sma_study(local_id: u64, period: i64, visible: bool) -> WorkspaceChartStudyState {
        WorkspaceChartStudyState {
            line_width: 0,
            output_colors: Vec::new(),
            local_id,
            identifier: aeris_study_sdk::BUILTIN_SMA_IDENTIFIER.to_string(),
            implementation_revision: aeris_study_sdk::BUILTIN_SMA_IMPLEMENTATION_REVISION,
            settings: vec![WorkspaceStudySettingState {
                identifier: aeris_study_sdk::BUILTIN_SMA_PERIOD_SETTING.to_string(),
                value: Some(workspace_study_setting_state::Value::Integer(period)),
            }],
            dependencies: vec![WorkspaceStudyDependencyState {
                kind: WorkspaceStudyDependencyKind::CurrentChartSeries as i32,
                streams: vec![WorkspaceStudyMarketStream::Bars as i32],
                ..WorkspaceStudyDependencyState::default()
            }],
            visible,
            output_identifiers: vec![aeris_study_sdk::BUILTIN_SMA_OUTPUT_IDENTIFIER.to_string()],
        }
    }

    fn persisted_bollinger_study(local_id: u64, visible: bool) -> WorkspaceChartStudyState {
        WorkspaceChartStudyState {
            line_width: 0,
            output_colors: Vec::new(),
            local_id,
            identifier: aeris_study_sdk::BUILTIN_BOLLINGER_IDENTIFIER.to_string(),
            implementation_revision: aeris_study_sdk::BUILTIN_BOLLINGER_IMPLEMENTATION_REVISION,
            settings: vec![
                WorkspaceStudySettingState {
                    identifier: aeris_study_sdk::BUILTIN_BOLLINGER_PERIOD_SETTING.to_string(),
                    value: Some(workspace_study_setting_state::Value::Integer(20)),
                },
                WorkspaceStudySettingState {
                    identifier: aeris_study_sdk::BUILTIN_BOLLINGER_DEVIATION_SETTING.to_string(),
                    value: Some(workspace_study_setting_state::Value::Decimal(
                        WorkspaceStudyDecimalState {
                            mantissa: 2,
                            scale: 0,
                        },
                    )),
                },
            ],
            dependencies: vec![WorkspaceStudyDependencyState {
                kind: WorkspaceStudyDependencyKind::CurrentChartSeries as i32,
                streams: vec![WorkspaceStudyMarketStream::Bars as i32],
                ..WorkspaceStudyDependencyState::default()
            }],
            visible,
            output_identifiers: vec![
                aeris_study_sdk::BUILTIN_BOLLINGER_UPPER_OUTPUT_IDENTIFIER.to_string(),
                aeris_study_sdk::BUILTIN_BOLLINGER_MIDDLE_OUTPUT_IDENTIFIER.to_string(),
                aeris_study_sdk::BUILTIN_BOLLINGER_LOWER_OUTPUT_IDENTIFIER.to_string(),
            ],
        }
    }

    fn round_trip_order_flow() -> WorkspaceOrderFlowSettingsState {
        WorkspaceOrderFlowSettingsState {
            display_mode: 2,
            show_cumulative_delta: true,
            show_delta_histogram: true,
            ticks_per_row: 5,
            study_visibility_revision: 1,
            big_trades: Some(WorkspaceBigTradesState {
                filter: 3,
                minimum_volume_bits: 25.0_f64.to_bits(),
                size: 2,
                show_volume: false,
                hidden: true,
            }),
            order_book_depth: Some(false),
            cumulative_delta_style: 1,
            cumulative_delta: Some(WorkspaceCumulativeDeltaState {
                reset: 1,
                line_color: "#112233".to_string(),
                up_color: String::new(),
                down_color: "#44556680".to_string(),
            }),
            delta_histogram: Some(WorkspaceDeltaHistogramState {
                up_color: "#26A69A".to_string(),
                down_color: String::new(),
            }),
            order_book_depth_options: Some(WorkspaceOrderBookDepthState {
                levels_per_side: 60,
                max_width: 200,
                opacity_percent: 70,
                hide_sizes: true,
                bid_color: String::new(),
                ask_color: "#EF5350".to_string(),
            }),
            depth_heatmap: Some(false),
            open_interest: Some(true),
            open_interest_options: Some(aeris_contracts::WorkspaceOpenInterestState {
                style: 1,
                line_color: String::new(),
                up_color: "#00C853".to_string(),
                down_color: "#FF1744".to_string(),
            }),
            liquidations: Some(true),
            liquidations_options: Some(aeris_contracts::WorkspaceLiquidationsState {
                style: 1,
                unit: 0,
                long_color: "#FF1744".to_string(),
                short_color: "#00C853".to_string(),
            }),
        }
    }

    fn round_trip_chart_state() -> WorkspaceChartState {
        WorkspaceChartState {
            chart_type: "bars".to_string(),
            chart_state_json: r#"[{"id":1,"kind":"horizontal_line","pane_index":0,"points":[{"logical":0.0,"price":42000.0}]}]"#.to_string(),
            indicators: vec![
                WorkspaceChartIndicatorState {
                    kind: "rsi".to_string(),
                    visible: true,
                    volume: None,
                    session_profile: None,
                },
                WorkspaceChartIndicatorState {
                    kind: "volume".to_string(),
                    visible: true,
                    volume: Some(WorkspaceVolumeSettingsState {
                        up_color: "#26A69A80".to_string(),
                        down_color: String::new(),
                        average_enabled: true,
                        average_kind: 1,
                        average_length: 50,
                        average_color: "#FF9800".to_string(),
                        placement: 1,
                    }),
                    session_profile: None,
                },
            ],
            price_axis: Some(WorkspacePriceAxisState {
                flags: 1 | 2 | 64,
                mode: 0,
                left: false,
                precision: Some(2),
            }),
            locked_drawing_ids: vec![1],
            crosshair_mode: 1,
            price_alerts: Vec::new(),
            studies: vec![
                persisted_sma_study(1, 50, false),
                persisted_bollinger_study(2, true),
            ],
            appearance: Some(WorkspaceChartAppearanceState {
                grid_visible: false,
                grid_color: "#334155".to_string(),
                grid_style: 2,
                crosshair_color: "#94a3b8".to_string(),
                crosshair_width: 2,
                crosshair_style: 1,
                up_color: "#10b981".to_string(),
                down_color: "#ef4444".to_string(),
                wick_up_color: "#34d399".to_string(),
                wick_down_color: "#f87171".to_string(),
                border_up_color: "#059669".to_string(),
                border_down_color: "#dc2626".to_string(),
                wick_visible: true,
                border_visible: false,
                open_visible: true,
                thin_bars: false,
                line_color: "#3b82f6".to_string(),
                line_width: 3,
                line_style: 0,
                area_top_color: "#2563eb".to_string(),
                baseline_top_color: "#22c55e".to_string(),
                baseline_bottom_color: "#ef4444".to_string(),
                background_color: "#0b1220".to_string(),
                text_color: "#e2e8f0".to_string(),
                area_bottom_color: "#2563eb00".to_string(),
                crosshair_style_custom: Some(true),
                axis_border_color: "#475569".to_string(),
                axis_text_color: "theme".to_string(),
                axis_borders_visible: Some(false),
            }),
            order_flow: Some(round_trip_order_flow()),
            context_panel_visible: true,
            context_panel_tab: 2,
            chart_link_group: 0,
            chart_link_flags: 0,
            context_panel_height: 320,
            time_zone: "America/New_York".to_string(),
            show_order_management_lines: Some(false),
            show_execution_marks: Some(true),
            extend_order_lines_left: Some(false),
            legend: Some(WorkspaceChartLegendState {
                show_symbol: Some(true),
                show_symbol_values: Some(false),
                show_indicators: Some(false),
                show_indicator_values: Some(true),
                show_symbol_logo: Some(false),
                indicators_collapsed: Some(true),
            }),
            instrument_drawings: vec![WorkspaceInstrumentDrawingsState {
                provider: "hyperliquid".to_string(),
                instrument_id: "ETH".to_string(),
                chart_state_json: r#"[{"id":4,"kind":"trend_line","pane_index":0,"points":[{"logical":1.0,"price":3000.0},{"logical":5.0,"price":3100.0}]}]"#.to_string(),
                locked_drawing_ids: vec![4],
                pane_id: 0,
            }],
            pane_heights: vec![WorkspaceChartPaneHeightState {
                content: "volume".to_string(),
                share_basis_points: 1_200,
            }],
            tpo: Some(round_trip_tpo()),
        }
    }

    fn round_trip_tpo() -> aeris_contracts::WorkspaceSessionProfileState {
        aeris_contracts::WorkspaceSessionProfileState {
            tpo_cells: 1,
            tpo_period_minutes: 15,
            tpo_initial_balance_periods: 3,
            value_area_percent: 68,
            ..aeris_contracts::WorkspaceSessionProfileState::default()
        }
    }

    fn chart_settings_template(name: impl Into<String>) -> WorkspaceChartSettingsTemplateState {
        WorkspaceChartSettingsTemplateState {
            name: name.into(),
            appearance: round_trip_chart_state().appearance,
            crosshair_mode: 1,
            time_zone: "Europe/London".to_string(),
            show_order_management_lines: Some(false),
            show_execution_marks: Some(true),
            extend_order_lines_left: Some(false),
            legend: round_trip_chart_state().legend,
        }
    }

    #[test]
    fn sanitizer_preserves_supported_time_zones_and_drops_unknown_ones_to_legacy_default() {
        let mut workspace = default_workspace();
        let pane = workspace.workspace_tabs[0].panes.first_mut().expect("pane");
        pane.chart = Some(round_trip_chart_state());
        let sanitized = sanitize_workspace(workspace.clone());
        assert_eq!(
            sanitized.workspace_tabs[0].panes[0]
                .chart
                .as_ref()
                .expect("chart")
                .time_zone,
            "America/New_York"
        );

        workspace.workspace_tabs[0].panes[0]
            .chart
            .as_mut()
            .expect("chart")
            .time_zone = "Mars/Olympus_Mons".to_string();
        let sanitized = sanitize_workspace(workspace);
        assert_eq!(
            sanitized.workspace_tabs[0].panes[0]
                .chart
                .as_ref()
                .expect("chart")
                .time_zone,
            ""
        );
    }

    #[test]
    fn workspace_file_round_trip_preserves_layout_symbol_and_timeframe() {
        let path = temporary_workspace_path();
        let mut workspace = default_workspace();
        workspace.active_workspace_id = 42;
        workspace.workspace_revision = 9;
        workspace.layout_generation = 17;

        workspace.saved_layouts[0].name = "Execution".to_string();

        let tab = workspace.workspace_tabs.first_mut().expect("default tab");
        tab.workspace_id = 42;
        tab.label = "Execution".to_string();
        tab.active_pane_id = 8;
        tab.generation = 6;

        let first = tab.panes.first_mut().expect("default pane");
        first.pane_id = 7;
        first.consumer_id = 17;
        first.size_basis_points = 4_000;
        first.side_panel_visibility = 3;
        first.side_panel_width = 420;
        first.side_panel_split_basis_points = 6_250;
        // The saved layout owns drawings; a current workspace keeps none on its panes.
        first.chart = Some(WorkspaceChartState {
            chart_state_json: String::new(),
            locked_drawing_ids: Vec::new(),
            instrument_drawings: Vec::new(),
            ..round_trip_chart_state()
        });
        let instrument = first.instrument.as_mut().expect("default instrument");
        instrument.instrument_id = "hyperliquid:perp:ETH".to_string();
        instrument.provider_symbol = "ETH".to_string();
        instrument.display_symbol = "ETH-USDC".to_string();
        let alert_instrument = instrument.clone();
        first
            .chart
            .as_mut()
            .expect("chart state")
            .price_alerts
            .push(price_alert(alert_instrument));
        first.interval = ChartInterval::Minute5.label().to_string();

        let mut second = first.clone();
        second.pane_id = 8;
        second.consumer_id = 18;
        second.size_basis_points = 6_000;
        second
            .instrument
            .as_mut()
            .expect("second instrument")
            .instrument_id = "hyperliquid:perp:SOL".to_string();
        second
            .instrument
            .as_mut()
            .expect("second instrument")
            .provider_symbol = "SOL".to_string();
        second
            .instrument
            .as_mut()
            .expect("second instrument")
            .display_symbol = "SOL-USDC".to_string();
        second.interval = ChartInterval::Hour1.label().to_string();
        tab.panes.push(second);
        tab.layout = Some(WorkspaceLayoutState {
            pane_id: 0,
            split_axis: WorkspaceSplitAxis::Vertical as i32,
            ratio_basis_points: 4_000,
            first: Some(Box::new(WorkspaceLayoutState {
                pane_id: 7,
                split_axis: WorkspaceSplitAxis::Horizontal as i32,
                ratio_basis_points: 10_000,
                first: None,
                second: None,
            })),
            second: Some(Box::new(WorkspaceLayoutState {
                pane_id: 8,
                split_axis: WorkspaceSplitAxis::Horizontal as i32,
                ratio_basis_points: 10_000,
                first: None,
                second: None,
            })),
        });

        save_workspace_to_path(&workspace, &path).expect("workspace saves");
        let restored = load_workspace_from_path(&path).expect("workspace reloads");
        assert_eq!(restored, workspace);

        let parent = path.parent().expect("temporary workspace parent");
        std::fs::remove_dir_all(parent).expect("temporary workspace cleanup");
    }

    /// A workspace saved before the layout library: one tab whose two panes each kept their
    /// own drawings, and an order book docked without its ticket.
    fn workspace_before_layouts() -> WorkspaceState {
        let mut workspace = default_workspace();
        workspace.saved_layouts.clear();
        let tab = &mut workspace.workspace_tabs[0];
        tab.saved_layout_id = 0;
        tab.label = "Execution".to_string();
        let mut second = tab.panes[0].clone();
        second.pane_id = 2;
        second.consumer_id = 2;
        second
            .instrument
            .as_mut()
            .expect("instrument")
            .instrument_id = "hyperliquid:perp:SOL".to_string();
        tab.panes[0].chart = Some(round_trip_chart_state());
        tab.panes[0].side_panel_visibility =
            u32::from(super::super::SidePanel::OrderBook.persisted_bit());
        second.chart = Some(WorkspaceChartState {
            instrument_drawings: Vec::new(),
            ..round_trip_chart_state()
        });
        tab.panes.push(second);
        tab.active_pane_id = 2;
        tab.layout = Some(WorkspaceLayoutState {
            pane_id: 0,
            split_axis: WorkspaceSplitAxis::Vertical as i32,
            ratio_basis_points: 5_000,
            first: Some(Box::new(WorkspaceLayoutState {
                pane_id: 1,
                ..WorkspaceLayoutState::default()
            })),
            second: Some(Box::new(WorkspaceLayoutState {
                pane_id: 2,
                ..WorkspaceLayoutState::default()
            })),
        });
        workspace
    }

    #[test]
    fn a_workspace_saved_before_layouts_migrates_its_drawings_into_one_layout_once() {
        let path = temporary_workspace_path();
        save_workspace_to_path(&workspace_before_layouts(), &path).expect("workspace saves");
        let restored = load_workspace_from_path(&path).expect("workspace reloads");

        let [layout] = restored.saved_layouts.as_slice() else {
            panic!("one layout per tab: {:?}", restored.saved_layouts);
        };
        let tab = &restored.workspace_tabs[0];
        assert_eq!(
            (tab.saved_layout_id, tab.label.as_str()),
            (layout.layout_id, "Untitled")
        );
        assert_eq!(
            layout.name, "Untitled",
            "a tab's pre-layout label was never shown, so it does not name its layout"
        );
        assert!(
            layout.autosave,
            "a migrated tab keeps saving on every change"
        );
        assert_eq!(
            layout.tab,
            Some(super::super::layout_library::normalized_layout_tab(tab))
        );
        let instruments = layout
            .instrument_drawings
            .iter()
            .map(|drawings| drawings.instrument_id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            instruments,
            ["hyperliquid:perp:SOL", "ETH", "hyperliquid:perp:BTC"],
            "the active pane's drawings first, then the other pane's"
        );
        for pane in &tab.panes {
            let chart = pane.chart.as_ref().expect("chart");
            assert!(
                chart.instrument_drawings.is_empty(),
                "the layout owns drawings"
            );
            assert_eq!(chart.chart_state_json, "");
            assert_eq!(chart.locked_drawing_ids, Vec::<u32>::new());
        }
        let order_entry = u32::from(super::super::SidePanel::OrderEntry.persisted_bit());
        assert_eq!(
            tab.panes[0].side_panel_visibility & order_entry,
            0,
            "the current schema does not dock the ticket into the order book again"
        );

        save_workspace_to_path(&restored, &path).expect("migrated workspace saves");
        let reloaded = load_workspace_from_path(&path).expect("migrated workspace reloads");
        assert_eq!(reloaded, restored, "the migration runs once");

        let parent = path.parent().expect("temporary workspace parent");
        std::fs::remove_dir_all(parent).expect("temporary workspace cleanup");
    }

    #[test]
    fn a_manual_layout_restarts_at_its_saved_version() {
        let path = temporary_workspace_path();
        let mut workspace = sanitize_workspace(workspace_before_layouts());
        workspace.saved_layouts[0].autosave = false;
        let saved_version = workspace.saved_layouts[0].tab.clone();
        let tab = &mut workspace.workspace_tabs[0];
        tab.panes[0].size_basis_points = 2_500;
        assert_ne!(
            Some(super::super::layout_library::normalized_layout_tab(tab)),
            saved_version
        );

        save_workspace_to_path(&workspace, &path).expect("workspace saves");
        let restored = load_workspace_from_path(&path).expect("workspace reloads");
        let tab = &restored.workspace_tabs[0];
        assert_eq!(
            Some(super::super::layout_library::normalized_layout_tab(tab)),
            saved_version,
            "unsaved changes are discarded"
        );
        assert_eq!(tab.workspace_id, workspace.workspace_tabs[0].workspace_id);
        assert!(
            tab.panes.iter().all(|pane| pane.pane_id > 2),
            "reopened panes take fresh identities"
        );

        let parent = path.parent().expect("temporary workspace parent");
        std::fs::remove_dir_all(parent).expect("temporary workspace cleanup");
    }

    #[test]
    fn workspace_writer_and_reader_round_trip_every_chart_interval_for_every_provider() {
        for presentation in aeris_market_providers::built_in_provider_presentations() {
            for interval in ChartInterval::ALL {
                let path = temporary_workspace_path();
                let mut workspace = default_workspace();
                let pane = &mut workspace.workspace_tabs[0].panes[0];
                pane.interval = interval.label().to_string();
                pane.series = None;
                pane.instrument
                    .as_mut()
                    .expect("default instrument")
                    .provider = presentation.id.to_string();

                save_workspace_to_path(&workspace, &path).expect("workspace saves");
                let restored = load_workspace_from_path(&path).expect("workspace reloads");
                assert_eq!(
                    aeris_market_runtime::persisted_interval(
                        &restored.workspace_tabs[0].panes[0].interval
                    ),
                    Some(interval),
                    "{} {}",
                    presentation.id,
                    interval.label()
                );
                std::fs::remove_dir_all(path.parent().expect("temporary workspace parent"))
                    .expect("temporary workspace cleanup");
            }
        }
    }

    #[test]
    fn workspace_sanitizer_clears_a_watchlist_flag_that_is_not_a_color() {
        let mut workspace = default_workspace();
        workspace.watchlist_entries[0].flag_color = "blue".to_string();

        let sanitized = sanitize_workspace(workspace);

        assert_eq!(sanitized.watchlist_entries.len(), 1);
        assert_eq!(sanitized.watchlist_entries[0].flag_color, "");
    }

    #[test]
    fn workspace_sanitizer_bounds_and_deduplicates_watchlist_state() {
        let mut workspace = default_workspace();
        let instrument = workspace.watchlist_entries[0]
            .instrument
            .clone()
            .expect("default watchlist instrument");
        workspace.watchlist_entries[0].flag_color = "335cff".to_string();
        workspace
            .watchlist_entries
            .push(WorkspaceWatchlistEntryState {
                instrument: Some(instrument),
                flag_color: "#F23645".to_string(),
            });
        workspace
            .watchlist_entries
            .push(WorkspaceWatchlistEntryState {
                instrument: None,
                flag_color: String::new(),
            });
        let pane = &mut workspace.workspace_tabs[0].panes[0];
        pane.side_panel_visibility = u32::MAX;
        pane.side_panel_width = 9_000;
        pane.side_panel_split_basis_points = 10_000;

        let sanitized = sanitize_workspace(workspace);

        assert_eq!(sanitized.watchlist_entries.len(), 1);
        assert_eq!(sanitized.watchlist, vec!["BTC-USDC"]);
        assert_eq!(
            sanitized.watchlist_entries[0].flag_color, "#335CFF",
            "the first entry keeps its flag, normalized"
        );
        let pane = &sanitized.workspace_tabs[0].panes[0];
        assert_eq!(pane.side_panel_visibility, 15);
        assert_eq!(pane.side_panel_width, 480);
        assert_eq!(pane.side_panel_split_basis_points, 9_500);
    }

    #[test]
    fn workspaces_saved_with_the_ticket_in_the_order_book_open_the_order_entry_panel() {
        let mut legacy = default_workspace();
        legacy.schema_revision = 1;
        // Order book and watchlist open; a closed book keeps the ticket closed too.
        legacy.workspace_tabs[0].panes[0].side_panel_visibility = 0b011;
        let mut closed_book = legacy.workspace_tabs[0].panes[0].clone();
        closed_book.pane_id = 2;
        closed_book.side_panel_visibility = 0b010;
        legacy.workspace_tabs[0].panes.push(closed_book);

        let migrated = workspace_migrations::migrate_workspace(legacy, 1, None);

        assert_eq!(migrated.schema_revision, CURRENT_WORKSPACE_SCHEMA);
        let panes = &migrated.workspace_tabs[0].panes;
        assert_eq!(panes[0].side_panel_visibility, 0b1011);
        assert_eq!(panes[1].side_panel_visibility, 0b010);

        let mut current = migrated;
        current.workspace_tabs[0].panes[0].side_panel_visibility = 0b001;
        let remigrated =
            workspace_migrations::migrate_workspace(current, CURRENT_WORKSPACE_SCHEMA, None);
        assert_eq!(
            remigrated.workspace_tabs[0].panes[0].side_panel_visibility, 0b001,
            "a current workspace may keep the order book open without the ticket"
        );
    }

    #[test]
    fn workspace_sanitizer_preserves_supported_provider_selections() {
        for (provider, instrument_id, symbol, entitlement) in [
            (
                "rithmic",
                "rithmic-test:CME:MNQ",
                "MNQ",
                "rithmic-test:CME:MNQ",
            ),
            (
                "hyperliquid",
                "hyperliquid:perp:BTC",
                "BTC",
                "hyperliquid-public",
            ),
        ] {
            let mut workspace = default_workspace();
            workspace.provider = provider.to_string();
            workspace.market = symbol.to_string();
            let pane = workspace.workspace_tabs[0].panes.first_mut().expect("pane");
            let instrument = pane.instrument.as_mut().expect("instrument");
            instrument.provider = provider.to_string();
            instrument.instrument_id = instrument_id.to_string();
            instrument.provider_symbol = symbol.to_string();
            instrument.display_symbol = symbol.to_string();
            instrument.entitlement_id = entitlement.to_string();

            let sanitized = sanitize_workspace(workspace);
            let pane = sanitized.workspace_tabs[0].panes.first().expect("pane");
            assert_eq!(sanitized.provider, provider);
            assert_eq!(
                pane.instrument.as_ref().expect("instrument").provider,
                provider
            );
            assert_eq!(
                pane.instrument.as_ref().expect("instrument").entitlement_id,
                entitlement
            );
            assert_eq!(pane.interval, ChartInterval::Minute1.label());
        }
    }

    #[test]
    fn workspace_sanitizer_rebases_process_local_instrument_generations() {
        let mut workspace = default_workspace();
        let pane = &mut workspace.workspace_tabs[0].panes[0];
        let instrument = pane.instrument.as_mut().expect("default pane instrument");
        instrument.session_generation = 3;
        instrument.selection_generation = 6;
        instrument.display_symbol = "BTC-PERP".to_string();
        let mut alert_instrument = instrument.clone();
        alert_instrument.session_generation = 8;
        alert_instrument.selection_generation = 11;
        pane.chart = Some(round_trip_chart_state());
        pane.chart
            .as_mut()
            .expect("chart state")
            .price_alerts
            .push(price_alert(alert_instrument));
        let watchlist = workspace.watchlist_entries[0]
            .instrument
            .as_mut()
            .expect("default watchlist instrument");
        watchlist.session_generation = 5;
        watchlist.selection_generation = 9;
        watchlist.display_symbol = "BTC-PERP".to_string();

        let sanitized = sanitize_workspace(workspace);

        let pane = &sanitized.workspace_tabs[0].panes[0];
        let instrument = pane.instrument.as_ref().expect("pane instrument survives");
        assert_eq!(instrument.session_generation, 1);
        assert_eq!(instrument.selection_generation, 1);
        assert_eq!(instrument.display_symbol, "BTC-USDC");
        let alert = pane
            .chart
            .as_ref()
            .expect("chart survives")
            .price_alerts
            .first()
            .expect("alert survives");
        let alert_instrument = alert
            .instrument
            .as_ref()
            .expect("alert instrument survives");
        assert_eq!(alert_instrument.session_generation, 1);
        assert_eq!(alert_instrument.selection_generation, 1);
        assert_eq!(alert_instrument.display_symbol, "BTC-USDC");
        let watchlist = sanitized.watchlist_entries[0]
            .instrument
            .as_ref()
            .expect("watchlist instrument survives");
        assert_eq!(watchlist.session_generation, 1);
        assert_eq!(watchlist.selection_generation, 1);
        assert_eq!(watchlist.display_symbol, "BTC-USDC");
    }

    #[test]
    fn workspace_sanitizer_migrates_retained_builder_display_without_touching_wire_identity() {
        let mut workspace = default_workspace();
        let pane = &mut workspace.workspace_tabs[0].panes[0];
        let instrument = pane.instrument.as_mut().expect("default pane instrument");
        instrument.instrument_id = "hyperliquid:builder:xyz:XYZ100".to_string();
        instrument.provider_symbol = "xyz:XYZ100".to_string();
        instrument.display_symbol = "xyz:XYZ100-PERP".to_string();
        instrument.venue_id = "xyz".to_string();

        let sanitized = sanitize_workspace(workspace);
        let instrument = sanitized.workspace_tabs[0].panes[0]
            .instrument
            .as_ref()
            .expect("builder instrument survives");
        assert_eq!(instrument.provider_symbol, "xyz:XYZ100");
        assert_eq!(instrument.instrument_id, "hyperliquid:builder:xyz:XYZ100");
        assert_eq!(instrument.venue_id, "xyz");
        assert_eq!(instrument.display_symbol, "XYZ100-USDC");
    }

    #[test]
    fn workspace_sanitizer_does_not_guess_unknown_builder_collateral() {
        let mut workspace = default_workspace();
        let instrument = workspace.workspace_tabs[0].panes[0]
            .instrument
            .as_mut()
            .expect("default pane instrument");
        instrument.instrument_id = "hyperliquid:builder:flx:BTC".to_string();
        instrument.provider_symbol = "flx:BTC".to_string();
        instrument.display_symbol = "flx:BTC-PERP".to_string();
        instrument.venue_id = "flx".to_string();

        let sanitized = sanitize_workspace(workspace);
        let instrument = sanitized.workspace_tabs[0].panes[0]
            .instrument
            .as_ref()
            .expect("builder instrument survives");
        assert_eq!(instrument.display_symbol, "flx:BTC-PERP");
        assert_eq!(instrument.provider_symbol, "flx:BTC");
    }

    #[test]
    fn released_workspace_files_load_and_a_corrupt_primary_falls_back_to_backup() {
        let path = temporary_workspace_path();
        let current = workspace_with_revision(12);
        write_workspace_artifact(&path, &current);
        let backup = workspace_container(&path).backup_path();
        let previous = workspace_with_revision(11);
        write_workspace_artifact(&backup, &previous);
        write_workspace_artifact(&path.with_extension("pb.tmp"), &workspace_with_revision(13));

        let (restored, from_file) = load_workspace_with_origin(&path);
        assert!(from_file);
        assert_eq!(
            restored,
            sanitize_workspace(current.clone()),
            "a released version's bare workspace file is the primary, migrated in memory"
        );

        std::fs::write(&path, b"corrupt current").expect("corrupt current writes");
        assert_eq!(
            load_workspace_with_origin(&path),
            (sanitize_workspace(previous.clone()), true),
            "a corrupt destination falls back to the released version's backup"
        );
        assert!(
            backup.is_file(),
            "loading must not rotate or remove the backup"
        );
        assert_eq!(
            load_workspace_fixture(&path),
            Ok(sanitize_workspace(previous.clone())),
            "the corrupt primary is moved aside and the recovered backup becomes the primary"
        );
        assert_eq!(
            std::fs::read(workspace_container(&path).quarantine_path(1))
                .expect("quarantined primary"),
            b"corrupt current"
        );
        assert_eq!(
            load_workspace_with_origin(&path),
            (sanitize_workspace(previous), true)
        );
        std::fs::remove_dir_all(path.parent().expect("temporary workspace parent"))
            .expect("temporary workspace cleanup");
    }

    #[test]
    fn a_truncated_workspace_restores_the_backup_and_is_quarantined() {
        let path = temporary_workspace_path();
        save_workspace(&workspace_with_revision(41), &path).expect("first workspace saves");
        save_workspace(&workspace_with_revision(42), &path).expect("second workspace saves");
        let saved = std::fs::read(&path).expect("enveloped workspace");
        assert!(saved.starts_with(&aeris_platform_runtime::DURABLE_CONTAINER_MAGIC));
        std::fs::write(&path, &saved[..saved.len() / 2]).expect("truncate workspace");

        let (restored, from_file) = load_workspace_with_origin(&path);
        assert!(from_file);
        assert_eq!(
            restored.workspace_revision, 41,
            "the last-good backup is restored"
        );
        assert_eq!(
            std::fs::read(workspace_container(&path).quarantine_path(1))
                .expect("quarantined primary"),
            &saved[..saved.len() / 2]
        );
        assert_eq!(
            load_workspace_for_readiness(&path)
                .expect("readiness reads the backup")
                .workspace_revision,
            41
        );
        std::fs::remove_dir_all(path.parent().expect("temporary workspace parent"))
            .expect("temporary workspace cleanup");
    }

    #[test]
    fn a_workspace_written_by_a_newer_version_opens_read_only_and_is_never_replaced() {
        let path = temporary_workspace_path();
        save_workspace_to_path(&workspace_with_revision(41), &path).expect("workspace saves");
        let newer = DurableContainer::new(
            path.clone(),
            MAXIMUM_WORKSPACE_FILE_BYTES,
            CURRENT_WORKSPACE_SCHEMA + 1,
        );
        newer
            .write(
                CURRENT_WORKSPACE_SCHEMA + 1,
                &workspace_with_revision(42).encode_to_vec(),
            )
            .expect("a newer schema writes");
        let written = std::fs::read(&path).expect("newer primary");

        let restored = restore_workspace(&path);
        assert_eq!(
            restored.outcome,
            RestoreOutcome::NewerVersion {
                found: CURRENT_WORKSPACE_SCHEMA + 1
            }
        );
        assert_eq!(restored.workspace, super::default_workspace());
        assert_eq!(std::fs::read(&path).expect("primary"), written);
        assert!(
            save_workspace_to_path(&workspace_with_revision(43), &path).is_err(),
            "a newer document is never overwritten"
        );
        assert_eq!(std::fs::read(&path).expect("primary"), written);
        assert!(
            !workspace_container(&path).quarantine_path(1).exists(),
            "a newer document is not quarantined"
        );
        assert!(
            load_workspace_for_readiness(&path).is_err(),
            "readiness refuses a workspace it cannot read"
        );
        std::fs::remove_dir_all(path.parent().expect("temporary workspace parent"))
            .expect("temporary workspace cleanup");
    }

    #[test]
    fn a_corrupt_workspace_with_a_backup_reports_the_quarantined_copy() {
        let path = temporary_workspace_path();
        save_workspace_to_path(&workspace_with_revision(41), &path).expect("first saves");
        save_workspace_to_path(&workspace_with_revision(42), &path).expect("second saves");
        std::fs::write(&path, b"\x00AERISDC truncated").expect("corrupt primary writes");

        let restored = restore_workspace(&path);
        let RestoreOutcome::RestoredFromFallback { quarantined } = &restored.outcome else {
            panic!("expected a fallback restore: {:?}", restored.outcome);
        };
        let quarantined = quarantined
            .clone()
            .expect("the corrupt primary was quarantined");
        assert_eq!(quarantined, workspace_container(&path).quarantine_path(1));
        assert!(quarantined.is_file());
        assert_eq!(restored.workspace.workspace_revision, 41);
        let reopened = restore_workspace(&path);
        assert_eq!(
            reopened.outcome,
            RestoreOutcome::Restored,
            "the recovered copy is the primary again, so the next launch restores it cleanly"
        );
        assert_eq!(reopened.workspace.workspace_revision, 41);
        std::fs::remove_dir_all(path.parent().expect("temporary workspace parent"))
            .expect("temporary workspace cleanup");
    }

    #[test]
    fn a_workspace_with_no_usable_copy_defaults_and_keeps_the_rejected_files() {
        let path = temporary_workspace_path();
        let parent = path.parent().expect("temporary workspace parent");
        std::fs::create_dir_all(parent).expect("workspace directory");
        std::fs::write(&path, b"\x00AERISDC truncated").expect("corrupt primary writes");

        let restored = restore_workspace(&path);
        let RestoreOutcome::Defaulted { reason } = &restored.outcome else {
            panic!("expected a defaulted restore: {:?}", restored.outcome);
        };
        assert_ne!(reason, "");
        assert_eq!(restored.workspace, super::default_workspace());
        assert!(
            workspace_container(&path).quarantine_path(1).is_file(),
            "the unreadable primary is kept as a quarantined copy"
        );
        assert!(!path.exists());
        std::fs::remove_dir_all(parent).expect("temporary workspace cleanup");
    }

    #[test]
    fn a_workspace_staged_by_a_crashed_write_is_restored() {
        let source = temporary_workspace_path();
        save_workspace(&workspace_with_revision(51), &source).expect("staged image saves");
        let path = temporary_workspace_path();
        let parent = path.parent().expect("temporary workspace parent");
        std::fs::create_dir_all(parent).expect("workspace directory");
        let staged = parent.join(format!(".{WORKSPACE_FILE}.4000000000-7.tmp"));
        std::fs::copy(&source, &staged).expect("crash leaves a staged workspace");

        assert_eq!(load_workspace(&path).workspace_revision, 51);
        save_workspace(&workspace_with_revision(52), &path).expect("next workspace saves");
        assert!(
            !staged.exists(),
            "the next save removes the abandoned stage"
        );
        assert_eq!(load_workspace(&path).workspace_revision, 52);
        for root in [source.parent(), Some(parent)].into_iter().flatten() {
            std::fs::remove_dir_all(root).expect("temporary workspace cleanup");
        }
    }

    #[test]
    fn released_workspace_payloads_never_start_with_the_container_magic() {
        for workspace in [
            default_workspace(),
            fixture_workspace(),
            workspace_with_revision(9),
        ] {
            let encoded = sanitize_workspace(workspace).encode_to_vec();
            assert_ne!(
                encoded.first(),
                Some(&aeris_platform_runtime::DURABLE_CONTAINER_MAGIC[0]),
                "protobuf field number 0 is invalid, so a workspace message never starts with NUL"
            );
        }
        assert!(WorkspaceState::decode(&[0_u8, 1][..]).is_err());
    }

    #[test]
    fn workspace_loader_needs_no_backup_or_staging_file() {
        let path = temporary_workspace_path();
        let first = workspace_with_revision(41);
        let second = workspace_with_revision(42);
        save_workspace_to_path(&first, &path).expect("first workspace saves");
        save_workspace_to_path(&second, &path).expect("second workspace saves");

        assert!(path.is_file());
        assert_eq!(
            load_workspace_from_path(&path).expect("published workspace reloads"),
            second
        );
        std::fs::remove_dir_all(path.parent().expect("temporary workspace parent"))
            .expect("temporary workspace cleanup");
    }

    #[test]
    fn workspace_file_round_trip_preserves_unavailable_trusted_native_study_state() {
        let path = temporary_workspace_path();
        let mut workspace = default_workspace();
        let chart = workspace.workspace_tabs[0].panes[0]
            .chart
            .get_or_insert_with(WorkspaceChartState::default);
        let custom = WorkspaceChartStudyState {
            line_width: 0,
            output_colors: Vec::new(),
            local_id: 41,
            identifier: "example.workspace_reconnect".to_string(),
            implementation_revision: 3,
            settings: vec![WorkspaceStudySettingState {
                identifier: "period".to_string(),
                value: Some(workspace_study_setting_state::Value::Integer(37)),
            }],
            dependencies: vec![WorkspaceStudyDependencyState {
                kind: WorkspaceStudyDependencyKind::CurrentChartSeries as i32,
                streams: vec![WorkspaceStudyMarketStream::Bars as i32],
                ..WorkspaceStudyDependencyState::default()
            }],
            visible: false,
            output_identifiers: vec!["value".to_string()],
        };
        chart.studies = vec![custom.clone()];

        save_workspace_to_path(&workspace, &path).expect("workspace saves");
        let restored = load_workspace_from_path(&path).expect("workspace reloads");
        assert_eq!(
            restored.workspace_tabs[0].panes[0]
                .chart
                .as_ref()
                .expect("restored chart")
                .studies,
            vec![custom]
        );

        let parent = path.parent().expect("temporary workspace parent");
        std::fs::remove_dir_all(parent).expect("temporary workspace cleanup");
    }

    #[test]
    fn saved_workspace_with_a_retired_builtin_study_reopens_with_its_other_studies() {
        let path = temporary_workspace_path();
        let mut workspace = default_workspace();
        let chart = workspace.workspace_tabs[0].panes[0]
            .chart
            .get_or_insert_with(WorkspaceChartState::default);
        let ribbon = WorkspaceChartStudyState {
            line_width: 0,
            output_colors: Vec::new(),
            local_id: 1,
            identifier: "builtin.ema_ribbon".to_string(),
            implementation_revision: 1,
            settings: [5, 10, 20, 50, 200]
                .into_iter()
                .enumerate()
                .map(|(index, period)| WorkspaceStudySettingState {
                    identifier: format!("period_{}", index + 1),
                    value: Some(workspace_study_setting_state::Value::Integer(period)),
                })
                .collect(),
            dependencies: vec![WorkspaceStudyDependencyState {
                kind: WorkspaceStudyDependencyKind::CurrentChartSeries as i32,
                streams: vec![WorkspaceStudyMarketStream::Bars as i32],
                ..WorkspaceStudyDependencyState::default()
            }],
            visible: true,
            output_identifiers: (1..=5).map(|index| format!("ema_{index}")).collect(),
        };
        let sma = persisted_sma_study(2, 20, true);
        let mut ribbon_dependent = persisted_sma_study(3, 5, true);
        ribbon_dependent.dependencies = vec![WorkspaceStudyDependencyState {
            kind: WorkspaceStudyDependencyKind::StudyOutput as i32,
            study_local_id: 1,
            output_identifier: "ema_1".to_string(),
            ..WorkspaceStudyDependencyState::default()
        }];
        chart.studies = vec![ribbon, sma.clone(), ribbon_dependent];
        let pane_count = workspace.workspace_tabs[0].panes.len();
        std::fs::create_dir_all(path.parent().expect("temporary workspace parent"))
            .expect("temporary workspace directory");
        // A released 1.x artifact is the bare payload at the payload revision those builds wrote.
        workspace.schema_revision = 2;
        std::fs::write(&path, workspace.encode_to_vec()).expect("released workspace writes");

        let restored = load_workspace_from_path(&path).expect("workspace reloads");

        assert_eq!(restored.workspace_tabs[0].panes.len(), pane_count);
        assert_eq!(
            restored.workspace_tabs[0].panes[0]
                .chart
                .as_ref()
                .expect("restored chart")
                .studies,
            vec![sma]
        );
        std::fs::remove_dir_all(path.parent().expect("temporary workspace parent"))
            .expect("temporary workspace cleanup");
    }

    #[test]
    fn sanitizer_keeps_only_dependency_ordered_study_graph() {
        let mut workspace = default_workspace();
        let chart = workspace.workspace_tabs[0].panes[0]
            .chart
            .get_or_insert_with(WorkspaceChartState::default);
        chart.studies = vec![
            persisted_sma_study(1, 20, true),
            WorkspaceChartStudyState {
                line_width: 0,
                output_colors: Vec::new(),
                local_id: 2,
                identifier: aeris_study_sdk::BUILTIN_SMA_IDENTIFIER.to_string(),
                implementation_revision: aeris_study_sdk::BUILTIN_SMA_IMPLEMENTATION_REVISION,
                settings: vec![WorkspaceStudySettingState {
                    identifier: aeris_study_sdk::BUILTIN_SMA_PERIOD_SETTING.to_string(),
                    value: Some(workspace_study_setting_state::Value::Integer(5)),
                }],
                dependencies: vec![WorkspaceStudyDependencyState {
                    kind: WorkspaceStudyDependencyKind::StudyOutput as i32,
                    study_local_id: 1,
                    output_identifier: "sma".to_string(),
                    ..WorkspaceStudyDependencyState::default()
                }],
                visible: true,
                output_identifiers: vec!["sma".to_string()],
            },
            WorkspaceChartStudyState {
                line_width: 0,
                output_colors: Vec::new(),
                local_id: 3,
                identifier: aeris_study_sdk::BUILTIN_SMA_IDENTIFIER.to_string(),
                implementation_revision: aeris_study_sdk::BUILTIN_SMA_IMPLEMENTATION_REVISION,
                settings: vec![WorkspaceStudySettingState {
                    identifier: aeris_study_sdk::BUILTIN_SMA_PERIOD_SETTING.to_string(),
                    value: Some(workspace_study_setting_state::Value::Integer(5)),
                }],
                dependencies: vec![WorkspaceStudyDependencyState {
                    kind: WorkspaceStudyDependencyKind::StudyOutput as i32,
                    study_local_id: 4,
                    output_identifier: "sma".to_string(),
                    ..WorkspaceStudyDependencyState::default()
                }],
                visible: true,
                output_identifiers: vec!["sma".to_string()],
            },
        ];

        let sanitized = sanitize_workspace(workspace);
        let studies = &sanitized.workspace_tabs[0].panes[0]
            .chart
            .as_ref()
            .expect("chart remains")
            .studies;
        assert_eq!(studies.len(), 2);
        assert_eq!(studies[0].local_id, 1);
        assert_eq!(studies[1].local_id, 2);
    }

    #[test]
    fn sanitizer_keeps_study_colors_and_clears_a_malformed_list_without_dropping_the_study() {
        let mut workspace = default_workspace();
        let chart = workspace.workspace_tabs[0].panes[0]
            .chart
            .get_or_insert_with(WorkspaceChartState::default);
        let mut colored = persisted_sma_study(1, 20, true);
        colored.output_colors = vec!["#2962ff".to_string()];
        let mut overlong = persisted_sma_study(2, 50, true);
        overlong.output_colors = vec!["#2962ff".to_string(), "#ff6d00".to_string()];
        let mut control = persisted_sma_study(3, 100, true);
        control.output_colors = vec!["#29\n62ff".to_string()];
        chart.studies = vec![colored.clone(), overlong, control];

        let sanitized = sanitize_workspace(workspace);
        let studies = &sanitized.workspace_tabs[0].panes[0]
            .chart
            .as_ref()
            .expect("chart remains")
            .studies;
        assert_eq!(studies.len(), 3);
        assert_eq!(studies[0], colored);
        assert_eq!(studies[1].output_colors, Vec::<String>::new());
        assert_eq!(studies[2].output_colors, Vec::<String>::new());
    }

    #[test]
    fn sanitizer_drops_invalid_chart_appearance_without_dropping_the_chart() {
        let mut workspace = default_workspace();
        let chart = workspace.workspace_tabs[0].panes[0]
            .chart
            .get_or_insert_with(WorkspaceChartState::default);
        chart.appearance = Some(WorkspaceChartAppearanceState {
            grid_visible: true,
            grid_color: "#334155".to_string(),
            grid_style: 9,
            crosshair_color: "#94a3b8".to_string(),
            crosshair_width: 2,
            crosshair_style: 1,
            up_color: "#10b981".to_string(),
            down_color: "#ef4444".to_string(),
            wick_up_color: "#10b981".to_string(),
            wick_down_color: "#ef4444".to_string(),
            border_up_color: "#10b981".to_string(),
            border_down_color: "#ef4444".to_string(),
            wick_visible: true,
            border_visible: true,
            open_visible: true,
            thin_bars: true,
            line_color: "#3b82f6".to_string(),
            line_width: 2,
            line_style: 0,
            area_top_color: "#2563eb".to_string(),
            baseline_top_color: "#22c55e".to_string(),
            baseline_bottom_color: "#ef4444".to_string(),
            background_color: "theme".to_string(),
            text_color: "theme".to_string(),
            area_bottom_color: "theme".to_string(),
            crosshair_style_custom: Some(true),
            axis_border_color: String::new(),
            axis_text_color: String::new(),
            axis_borders_visible: None,
        });

        let sanitized = sanitize_workspace(workspace);
        let chart = sanitized.workspace_tabs[0].panes[0]
            .chart
            .as_ref()
            .expect("chart remains available");
        assert!(chart.appearance.is_none());
    }

    #[test]
    fn sanitizer_bounds_indicator_templates_and_drops_their_invalid_studies() {
        let template = |name: &str| WorkspaceIndicatorTemplateState {
            name: name.to_string(),
            ..WorkspaceIndicatorTemplateState::default()
        };
        let mut workspace = default_workspace();
        workspace.indicator_templates = (0..MAXIMUM_INDICATOR_TEMPLATES + 4)
            .map(|index| template(&format!("Template {index}")))
            .collect();
        workspace
            .indicator_templates
            .insert(1, template("TEMPLATE 0"));
        workspace.indicator_templates.insert(2, template(" "));
        workspace.indicator_templates[0].studies = vec![WorkspaceChartStudyState {
            local_id: 1,
            ..WorkspaceChartStudyState::default()
        }];

        let sanitized = sanitize_workspace(workspace);

        assert_eq!(
            sanitized.indicator_templates.len(),
            MAXIMUM_INDICATOR_TEMPLATES
        );
        assert_eq!(sanitized.indicator_templates[0].name, "Template 0");
        assert_eq!(sanitized.indicator_templates[1].name, "Template 1");
        assert!(
            sanitized.indicator_templates[0].studies.is_empty(),
            "a study without an implementation is dropped"
        );
    }

    #[test]
    fn sanitizer_bounds_and_validates_shared_chart_settings_templates() {
        let mut workspace = default_workspace();
        workspace.chart_settings_templates = (0..MAXIMUM_CHART_SETTINGS_TEMPLATES + 4)
            .map(|index| chart_settings_template(format!("Template {index}")))
            .collect();
        workspace
            .chart_settings_templates
            .insert(1, chart_settings_template("template 0"));
        workspace
            .chart_settings_templates
            .insert(2, chart_settings_template("\ninvalid"));
        workspace.default_chart_settings = Some(WorkspaceChartSettingsTemplateState {
            crosshair_mode: 99,
            ..chart_settings_template("Default")
        });

        let sanitized = sanitize_workspace(workspace);

        assert_eq!(
            sanitized.chart_settings_templates.len(),
            MAXIMUM_CHART_SETTINGS_TEMPLATES
        );
        assert_eq!(sanitized.chart_settings_templates[0].name, "Template 0");
        assert_eq!(sanitized.chart_settings_templates[1].name, "Template 1");
        assert!(sanitized.default_chart_settings.is_none());
    }

    #[test]
    fn sanitizer_bounds_drawing_templates_and_keeps_names_unique_per_kind() {
        let template = |kind: &str, name: &str| WorkspaceDrawingTemplateState {
            kind: kind.to_string(),
            name: name.to_string(),
            template_json: format!(r#"{{"name":"{name}","kind":"{kind}","options":{{}}}}"#),
        };
        let mut workspace = default_workspace();
        workspace.drawing_templates = vec![
            template("trend_line", "Orange"),
            template("trend_line", "orange"),
            template("rectangle", "Orange"),
            template("not_a_drawing", "Blue"),
            template("trend_line", "\nhidden"),
            WorkspaceDrawingTemplateState {
                template_json: String::new(),
                ..template("ray", "Empty")
            },
        ];
        workspace.drawing_templates.extend(
            (0..MAXIMUM_DRAWING_TEMPLATES).map(|index| template("ray", &format!("Ray {index}"))),
        );

        let sanitized = sanitize_workspace(workspace);

        assert_eq!(sanitized.drawing_templates.len(), MAXIMUM_DRAWING_TEMPLATES);
        assert_eq!(
            sanitized.drawing_templates[0],
            template("trend_line", "Orange")
        );
        assert_eq!(
            sanitized.drawing_templates[1],
            template("rectangle", "Orange")
        );
        assert_eq!(sanitized.drawing_templates[2].name, "Ray 0");
    }

    #[test]
    fn sanitizer_keeps_unique_valid_drawing_tool_defaults_and_drops_invalid_ones() {
        let entry = |kind: &str, options_json: &str| WorkspaceDrawingToolDefaultState {
            kind: kind.to_string(),
            options_json: options_json.to_string(),
        };
        let mut workspace = default_workspace();
        workspace.drawing_tool_defaults = vec![
            entry("trend_line", r#"{"width":1.0}"#),
            entry("trend_line", r#"{"width":3.0}"#),
            entry("horizontal_line", r#"{"width":4.0}"#),
            entry("not_a_drawing", r#"{"width":1.0}"#),
            entry("rectangle", "not json"),
            entry("ray", "[1,2,3]"),
            entry("arrow_line", ""),
            entry(
                "brush",
                &format!(
                    r#"{{"pad":"{}"}}"#,
                    "x".repeat(aeris_chart_integration::MAX_DRAWING_TEMPLATE_BYTES)
                ),
            ),
        ];

        let sanitized = sanitize_workspace(workspace);

        assert_eq!(
            sanitized.drawing_tool_defaults,
            vec![
                entry("trend_line", r#"{"width":1.0}"#),
                entry("horizontal_line", r#"{"width":4.0}"#),
            ]
        );
    }

    #[test]
    fn workspace_file_round_trip_keeps_valid_saved_scans_and_drops_invalid_ones() {
        use aeris_contracts::{
            WorkspaceScanComparison, WorkspaceScanConditionState, WorkspaceScanMatchMode,
            WorkspaceScanOperandKind, WorkspaceScanOperandState, WorkspaceScanStudyParameterState,
            WorkspaceScreenerScanState,
        };
        let sma = |period: i64| WorkspaceScanOperandState {
            kind: WorkspaceScanOperandKind::Study as i32,
            study: "sma".to_string(),
            study_parameters: vec![WorkspaceScanStudyParameterState {
                name: "period".to_string(),
                units: period,
                scale: 0,
            }],
            study_output: "value".to_string(),
            ..WorkspaceScanOperandState::default()
        };
        let scan = |name: &str, period: i64| WorkspaceScreenerScanState {
            name: name.to_string(),
            interval: "1D".to_string(),
            match_mode: WorkspaceScanMatchMode::All as i32,
            universe_limit: 100,
            conditions: vec![WorkspaceScanConditionState {
                left: Some(WorkspaceScanOperandState {
                    kind: WorkspaceScanOperandKind::Close as i32,
                    ..WorkspaceScanOperandState::default()
                }),
                comparison: WorkspaceScanComparison::Above as i32,
                right: Some(sma(period)),
                upper: None,
            }],
        };
        let path = temporary_workspace_path();
        let mut workspace = default_workspace();
        workspace.screener_scans =
            vec![scan("Trend", 20), scan("Zero period", 0), scan("trend", 50)];

        save_workspace_to_path(&workspace, &path).expect("workspace saves");
        let restored = load_workspace_from_path(&path).expect("workspace reloads");

        assert_eq!(restored.screener_scans, vec![scan("Trend", 20)]);
        std::fs::remove_dir_all(path.parent().expect("temporary workspace parent"))
            .expect("temporary workspace cleanup");
    }

    #[test]
    fn workspace_file_round_trip_preserves_templates_and_retires_host_default() {
        let path = temporary_workspace_path();
        let mut workspace = default_workspace();
        let saved = chart_settings_template("Scalping");
        let default = chart_settings_template("Default");
        workspace.chart_settings_templates = vec![saved.clone()];
        workspace.default_chart_settings = Some(default.clone());

        save_workspace_to_path(&workspace, &path).expect("workspace saves");
        let restored = load_workspace_from_path(&path).expect("workspace reloads");

        assert_eq!(restored.chart_settings_templates, vec![saved]);
        assert_eq!(restored.default_chart_settings, None);
        std::fs::remove_dir_all(path.parent().expect("temporary workspace parent"))
            .expect("temporary workspace cleanup");
    }

    #[test]
    fn legacy_framed_workspace_remains_readable_without_a_transport_runtime() {
        let current = temporary_workspace_path();
        let parent = current.parent().expect("temporary workspace parent");
        std::fs::create_dir_all(parent).expect("temporary workspace directory");
        let legacy_path = parent.join(LEGACY_WORKSPACE_FILE);
        let mut legacy_document = default_workspace();
        // A frame-era payload carries the revision its release wrote.
        legacy_document.schema_revision = 1;
        let envelope = workspace_migrations::LegacyWorkspaceEnvelope {
            protocol_version: workspace_migrations::LEGACY_WORKSPACE_PROTOCOL_VERSION,
            payload: Some(
                workspace_migrations::legacy_workspace_envelope::Payload::WorkspaceState(
                    legacy_document.clone(),
                ),
            ),
        };
        let payload = envelope.encode_to_vec();
        let length = u32::try_from(payload.len()).expect("legacy payload fits");
        let mut framed = length.to_be_bytes().to_vec();
        framed.extend_from_slice(&payload);
        std::fs::write(&legacy_path, framed).expect("legacy workspace writes");

        let (restored, raw_payload) =
            load_legacy_workspace_from_path(&legacy_path).expect("legacy workspace migrates");
        let expected = sanitize_workspace(workspace_migrations::migrate_workspace(
            legacy_document.clone(),
            0,
            None,
        ));
        assert_eq!(restored, expected);
        assert_eq!(raw_payload, payload);

        let restored = restore_workspace(&current);
        assert_eq!(restored.outcome, RestoreOutcome::Migrated { from: 0 });
        assert_eq!(restored.workspace, expected);
        assert!(
            legacy_path.exists(),
            "the migrated legacy frame stays for manual recovery"
        );
        assert_eq!(
            std::fs::read(parent.join("workspace-state.pb.pre-v3")).expect("pre-migration copy"),
            payload,
            "the raw frame payload is preserved before the first current-schema write"
        );
        assert_eq!(
            restore_workspace(&current).outcome,
            RestoreOutcome::Restored,
            "the migrated document opens as the current schema"
        );

        std::fs::remove_dir_all(parent).expect("temporary workspace cleanup");
    }

    #[test]
    fn the_first_current_schema_save_preserves_a_pre_migration_copy_once() {
        let path = temporary_workspace_path();
        let artifact = workspace_with_revision(12);
        write_workspace_artifact(&path, &artifact);
        let raw = std::fs::read(&path).expect("released artifact bytes");
        let copy_path = path.with_file_name("workspace-state.pb.pre-v3");

        save_workspace_to_path(&workspace_with_revision(13), &path).expect("workspace saves");
        assert_eq!(
            std::fs::read(&copy_path).expect("pre-migration copy"),
            raw,
            "the first current-schema write preserves the pre-migration payload"
        );
        assert!(
            std::fs::read(&path)
                .expect("enveloped workspace")
                .starts_with(&aeris_platform_runtime::DURABLE_CONTAINER_MAGIC),
            "the workspace is enveloped at the current schema"
        );

        std::fs::write(&copy_path, b"manual recovery copy").expect("copy replaced");
        save_workspace_to_path(&workspace_with_revision(14), &path).expect("workspace saves");
        assert_eq!(
            std::fs::read(&copy_path).expect("pre-migration copy"),
            b"manual recovery copy",
            "the copy is written once and never overwritten"
        );
        std::fs::remove_dir_all(path.parent().expect("temporary workspace parent"))
            .expect("temporary workspace cleanup");
    }

    #[test]
    fn saves_over_a_current_schema_workspace_write_no_pre_migration_copy() {
        let path = temporary_workspace_path();
        save_workspace_to_path(&workspace_with_revision(1), &path).expect("first save");
        save_workspace_to_path(&workspace_with_revision(2), &path).expect("second save");
        assert!(
            !path.with_file_name("workspace-state.pb.pre-v3").exists(),
            "a fresh workspace has no pre-migration document to preserve"
        );
        std::fs::remove_dir_all(path.parent().expect("temporary workspace parent"))
            .expect("temporary workspace cleanup");
    }

    #[test]
    fn a_bare_payload_beyond_the_released_revision_is_rejected() {
        let path = temporary_workspace_path();
        let parent = path.parent().expect("temporary workspace parent");
        std::fs::create_dir_all(parent).expect("temporary workspace directory");
        // No released build wrote a bare payload past revision 2; a newer build's document
        // always carries the envelope, so this shape is unrecognizable rather than newer.
        let mut impossible = default_workspace();
        impossible.schema_revision = CURRENT_WORKSPACE_SCHEMA;
        std::fs::write(&path, impossible.encode_to_vec()).expect("bare payload writes");

        assert!(
            load_workspace_for_readiness(&path).is_err(),
            "readiness refuses an unrecognizable payload before activation"
        );
        let restored = restore_workspace(&path);
        assert!(
            matches!(restored.outcome, RestoreOutcome::Defaulted { .. }),
            "the payload is rejected: {:?}",
            restored.outcome
        );
        assert!(workspace_container(&path).quarantine_path(1).exists());
        std::fs::remove_dir_all(parent).expect("temporary workspace cleanup");
    }

    #[test]
    fn an_enveloped_schema_1_development_file_migrates() {
        let path = temporary_workspace_path();
        let parent = path.parent().expect("temporary workspace parent");
        std::fs::create_dir_all(parent).expect("temporary workspace directory");
        let mut payload = workspace_with_revision(21);
        payload.schema_revision = 2;
        DurableContainer::new(path.clone(), MAXIMUM_WORKSPACE_FILE_BYTES, 1)
            .write(1, &payload.encode_to_vec())
            .expect("development envelope writes");

        let restored = restore_workspace(&path);
        assert_eq!(restored.outcome, RestoreOutcome::Migrated { from: 1 });
        assert_eq!(restored.workspace.schema_revision, CURRENT_WORKSPACE_SCHEMA);
        assert_eq!(restored.workspace.workspace_revision, 21);
        std::fs::remove_dir_all(parent).expect("temporary workspace cleanup");
    }

    #[test]
    fn schema_5_trading_overlays_turn_off_once_and_a_later_choice_persists() {
        let path = temporary_workspace_path();
        let parent = path.parent().expect("temporary workspace parent");
        std::fs::create_dir_all(parent).expect("temporary workspace directory");
        let mut released = workspace_with_revision(31);
        released.schema_revision = 5;
        released.workspace_tabs[0].panes[0].chart = Some(WorkspaceChartState {
            show_execution_marks: Some(true),
            extend_order_lines_left: Some(true),
            ..round_trip_chart_state()
        });
        released.chart_settings_templates = vec![WorkspaceChartSettingsTemplateState {
            show_execution_marks: Some(true),
            extend_order_lines_left: Some(true),
            ..chart_settings_template("Scalping")
        }];
        DurableContainer::new(path.clone(), MAXIMUM_WORKSPACE_FILE_BYTES, 5)
            .write(5, &released.encode_to_vec())
            .expect("schema 5 envelope writes");
        let overlays = |workspace: &WorkspaceState| {
            let chart = workspace.workspace_tabs[0].panes[0]
                .chart
                .as_ref()
                .expect("pane chart");
            let template = &workspace.chart_settings_templates[0];
            [
                chart.show_execution_marks,
                chart.extend_order_lines_left,
                template.show_execution_marks,
                template.extend_order_lines_left,
            ]
        };

        let mut migrated = load_workspace_fixture(&path).expect("schema 5 workspace migrates");
        assert_eq!(
            overlays(&migrated),
            [Some(false); 4],
            "the upgrade turns execution marks and extended order lines off"
        );

        let chart = migrated.workspace_tabs[0].panes[0]
            .chart
            .as_mut()
            .expect("pane chart");
        chart.show_execution_marks = Some(true);
        chart.extend_order_lines_left = Some(true);
        let template = &mut migrated.chart_settings_templates[0];
        template.show_execution_marks = Some(true);
        template.extend_order_lines_left = Some(true);
        save_workspace_fixture(&migrated, &path).expect("re-enabled workspace saves");
        let reloaded = load_workspace_fixture(&path).expect("current workspace reloads");
        assert_eq!(
            overlays(&reloaded),
            [Some(true); 4],
            "showing them again after the upgrade survives a reload"
        );
        std::fs::remove_dir_all(parent).expect("temporary workspace cleanup");
    }

    #[test]
    fn the_chrome_fold_reads_the_legacy_file_once_and_leaves_it_untouched() {
        let path = temporary_workspace_path();
        let parent = path.parent().expect("temporary workspace parent");
        let chrome_path = aeris_desktop::chart_chrome::chart_chrome_path(parent);
        std::fs::create_dir_all(chrome_path.parent().expect("chrome directory"))
            .expect("chrome directory");
        let legacy_chrome =
            "chart_type=line\nwindow_frame=frameless\ntrading_shortcuts=one_click\n";
        std::fs::write(&chrome_path, legacy_chrome).expect("legacy chrome file writes");
        write_workspace_artifact(&path, &workspace_with_revision(9));

        let restored = restore_workspace(&path);
        assert_eq!(restored.outcome, RestoreOutcome::Migrated { from: 2 });
        let chrome = restored
            .workspace
            .chart_chrome
            .as_ref()
            .expect("chrome folded");
        assert_eq!(chrome.chart_type, "line");
        assert_eq!(chrome.window_frame, "frameless");
        assert_eq!(chrome.trading_shortcuts, "one_click");
        assert_eq!(
            std::fs::read_to_string(&chrome_path).expect("chrome file remains"),
            legacy_chrome,
            "the old chrome file is never written again"
        );

        save_workspace_to_path(&restored.workspace, &path).expect("migrated workspace saves");
        assert_eq!(
            std::fs::read_to_string(&chrome_path).expect("chrome file remains"),
            legacy_chrome,
            "saving the folded document leaves the old chrome file untouched"
        );
        std::fs::remove_dir_all(parent).expect("temporary workspace cleanup");
    }

    #[test]
    fn folded_chrome_preferences_survive_a_restart_without_the_legacy_file() {
        let path = temporary_workspace_path();
        let parent = path.parent().expect("temporary workspace parent");
        let chrome_path = aeris_desktop::chart_chrome::chart_chrome_path(parent);
        std::fs::create_dir_all(chrome_path.parent().expect("chrome directory"))
            .expect("chrome directory");
        std::fs::write(&chrome_path, "chart_type=bars\n").expect("legacy chrome file writes");
        write_workspace_artifact(&path, &workspace_with_revision(3));

        let restored = restore_workspace(&path).workspace;
        assert_eq!(
            restored
                .chart_chrome
                .as_ref()
                .map(|chrome| chrome.chart_type.as_str()),
            Some("bars")
        );
        save_workspace_to_path(&restored, &path).expect("folded workspace saves");
        std::fs::remove_file(&chrome_path).expect("legacy chrome file removed");

        let reopened = restore_workspace(&path);
        assert_eq!(reopened.outcome, RestoreOutcome::Restored);
        let chrome = reopened
            .workspace
            .chart_chrome
            .as_ref()
            .expect("chrome survives the restart");
        assert_eq!(chrome.chart_type, "bars");
        std::fs::remove_dir_all(parent).expect("temporary workspace cleanup");
    }

    #[test]
    fn the_readiness_dry_run_runs_the_full_chain_without_writing() {
        let path = temporary_workspace_path();
        let parent = path.parent().expect("temporary workspace parent");
        let chrome_path = aeris_desktop::chart_chrome::chart_chrome_path(parent);
        std::fs::create_dir_all(chrome_path.parent().expect("chrome directory"))
            .expect("chrome directory");
        std::fs::write(&chrome_path, "chart_type=bars\n").expect("legacy chrome file writes");
        write_workspace_artifact(&path, &workspace_with_revision(9));
        let artifact_bytes = std::fs::read(&path).expect("released artifact bytes");

        let dry_run = load_workspace_for_readiness(&path).expect("readiness dry run migrates");
        assert_eq!(dry_run.schema_revision, CURRENT_WORKSPACE_SCHEMA);
        assert_eq!(dry_run.workspace_revision, 9);
        assert_eq!(
            dry_run
                .chart_chrome
                .as_ref()
                .map(|chrome| chrome.chart_type.as_str()),
            Some("bars"),
            "the dry run folds the legacy chrome file like a real load"
        );
        assert_eq!(
            dry_run,
            restore_workspace(&path).workspace,
            "readiness sees exactly the document startup would restore"
        );
        assert_eq!(
            std::fs::read(&path).expect("artifact unchanged"),
            artifact_bytes,
            "the dry run never rewrites the file"
        );
        assert!(
            !path.with_file_name("workspace-state.pb.pre-v3").exists(),
            "the dry run never writes the pre-migration copy"
        );
        assert_eq!(
            std::fs::read_to_string(&chrome_path).expect("chrome file unchanged"),
            "chart_type=bars\n"
        );
        std::fs::remove_dir_all(parent).expect("temporary workspace cleanup");
    }

    #[test]
    fn the_readiness_dry_run_surfaces_a_migration_failure() {
        let path = temporary_workspace_path();
        let parent = path.parent().expect("temporary workspace parent");
        std::fs::create_dir_all(parent).expect("temporary workspace directory");
        let legacy = path.with_file_name(LEGACY_WORKSPACE_FILE);
        std::fs::write(&legacy, b"not-a-legacy-frame").expect("legacy frame writes");

        let error = load_workspace_for_readiness(&path)
            .expect_err("readiness refuses a frame the chain cannot migrate");
        assert!(
            error.contains("legacy"),
            "the failure names the frame: {error}"
        );
        assert_eq!(
            std::fs::read(&legacy).expect("frame untouched"),
            b"not-a-legacy-frame"
        );
        assert!(
            !path.exists(),
            "the dry run never creates the workspace file"
        );
        std::fs::remove_dir_all(parent).expect("temporary workspace cleanup");
    }
}
