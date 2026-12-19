use super::native_ui::input::{SyntaxHighlighter, TextArea, TextareaState};
use super::native_ui::menu::{MenuAlign, MenuAnchor, MenuPanel, MenuPlacement, MenuRow, MenuSide};
use super::native_ui::theme::{platform_border_width, popover_colors, popover_surface};
use super::strategy_tester_panel::{
    StrategyReportKey, StrategyTesterSubtab, empty_curve_chart, strategy_tester_drawer,
};
use super::study_editor_highlight::{
    STUDY_API_QUICK_REF, STUDY_SNIPPETS, StudyCompletion, completion_prefix_at_cursor,
    diagnostic_token_byte_range, doc_at_byte_offset, line_column_to_byte_range,
    matching_completions, rust_syntax_highlighter_with_diagnostics,
};
use super::study_editor_store::{
    CompiledStudyArtifact, StudyProjectStore, cancel_active_study_build,
    compile_study_source_to_wasm_superseding, export_project_bundle_json, format_study_source,
    import_project_bundle_json, install_rust_dev_pack, install_wasm_sandbox_target,
    parse_study_source_spec, parse_study_source_spec_with_diagnostics, probe_study_dev_pack,
    probe_study_dev_pack_fresh, run_offline_preview_check, validate_study_source_static,
};
use super::*;
use aeris_design_system::ThemeColor;
use aeris_localization::{panels, tr};
use aeris_study_sdk::project::{
    StudyDiagnostic, StudyDiagnosticSeverity, StudyProjectLibrary, StudyProjectTemplate,
};
use aeris_study_sdk::sandbox::StudySandboxLimits;
use aeris_study_sdk::toolchain::{PreviewFixturePreset, StudyDevPackStatus};
use aeris_study_sdk::wasm_runtime::{
    CompiledWasmStudy, WasmStudyLogLevel, WasmStudyTelemetry, WasmStudyTelemetrySink,
};
use std::cell::RefCell;
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum StudyEditorDock {
    #[default]
    Floating,
    Right,
    Bottom,
}

impl StudyEditorDock {
    pub(super) fn panel_width(self, requested: f32, available: f32) -> f32 {
        let limit = match self {
            Self::Floating => available,
            Self::Right => (available - 320.0).max(380.0).min(available),
            Self::Bottom => return available,
        };
        requested.max(380.0).min(limit)
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum StudyEditorBottomTab {
    #[default]
    Console,
    StrategyTester,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum StudyEditorPopover {
    #[default]
    None,
    Scripts,
    More,
}

#[derive(Clone)]
pub(super) struct StudyEditorWidthDrag;

impl Render for StudyEditorWidthDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size(px(1.0)).opacity(0.0)
    }
}

#[derive(Clone)]
pub(super) struct StudyEditorHeightDrag;

impl Render for StudyEditorHeightDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size(px(1.0)).opacity(0.0)
    }
}

type HighlighterThemeKey = (ThemeColor, ThemeColor, ThemeColor, ThemeColor);

fn highlighter_theme_key(theme: &AerisTheme) -> HighlighterThemeKey {
    let colors = theme.colors;
    (
        colors.surface_primary,
        colors.primary,
        colors.purple,
        colors.text_primary,
    )
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum StudyEditorDrawer {
    #[default]
    Closed,
    Open(StudyEditorBottomTab),
}

impl StudyEditorDrawer {
    fn toggle(&mut self, tab: StudyEditorBottomTab) {
        *self = if *self == Self::Open(tab) {
            Self::Closed
        } else {
            Self::Open(tab)
        };
    }

    const fn is_open(self) -> bool {
        matches!(self, Self::Open(_))
    }

    const fn is_tab(self, tab: StudyEditorBottomTab) -> bool {
        match self {
            Self::Open(active) => matches!(
                (active, tab),
                (StudyEditorBottomTab::Console, StudyEditorBottomTab::Console)
                    | (
                        StudyEditorBottomTab::StrategyTester,
                        StudyEditorBottomTab::StrategyTester
                    )
            ),
            Self::Closed => false,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct EditorViewFlags(u8);

impl EditorViewFlags {
    const MINIMAP: u8 = 1 << 0;
    const LINE_NUMBERS: u8 = 1 << 1;
    const WORD_WRAP: u8 = 1 << 2;
    const FIND: u8 = 1 << 3;
    const SNIPPETS: u8 = 1 << 4;
    const HIDDEN: u8 = 1 << 5;

    const fn default_enabled() -> Self {
        Self(Self::MINIMAP | Self::LINE_NUMBERS)
    }

    const fn has(self, flag: u8) -> bool {
        self.0 & flag != 0
    }

    fn toggle(&mut self, flag: u8) -> bool {
        self.0 ^= flag;
        self.has(flag)
    }

    fn set(&mut self, flag: u8, enabled: bool) {
        if enabled {
            self.0 |= flag;
        } else {
            self.0 &= !flag;
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) enum StudyPublishStatus {
    #[default]
    Editing,
    Publishing,
    Failed(String),
}

impl StudyPublishStatus {
    const fn is_publishing(&self) -> bool {
        matches!(self, Self::Publishing)
    }

    fn error(&self) -> Option<&str> {
        match self {
            Self::Failed(message) => Some(message.as_str()),
            Self::Editing | Self::Publishing => None,
        }
    }
}

pub(super) struct StudyPublishDialogState {
    pub(super) project_id: String,
    pub(super) existing_cloud_id: Option<String>,
    pub(super) next_version: u32,
    pub(super) publisher_name: String,
    pub(super) signed_in: bool,
    pub(super) name_input: Entity<InputState>,
    pub(super) short_title_input: Entity<InputState>,
    pub(super) description_input: Entity<InputState>,
    pub(super) changelog_input: Entity<InputState>,
    pub(super) visibility: aeris_study_sdk::CloudStudyVisibility,
    pub(super) status: StudyPublishStatus,
}

pub(super) struct StudyEditorDialogState {
    pub(super) store: StudyProjectStore,
    pub(super) library: StudyProjectLibrary,
    pub(super) selected_id: Option<String>,
    pub(super) new_id_input: Entity<InputState>,
    pub(super) search_input: Entity<InputState>,
    pub(super) source_input: Entity<TextareaState>,
    pub(super) highlighter_cache: RefCell<(HighlighterThemeKey, SyntaxHighlighter)>,
    pub(super) diagnostics: Vec<StudyDiagnostic>,
    pub(super) live_diagnostics: Vec<StudyDiagnostic>,
    pub(super) diagnostics_handle: Arc<Mutex<Vec<StudyDiagnostic>>>,
    pub(super) autocomplete_items: Vec<&'static StudyCompletion>,
    pub(super) autocomplete_selection: usize,
    pub(super) autocomplete_prefix_start: usize,
    pub(super) autocomplete_prefix_end: usize,
    pub(super) hover_info: Option<(gpui::Point<gpui::Pixels>, String, Option<String>)>,
    pub(super) _source_subscription: gpui::Subscription,
    pub(super) status_message: Option<String>,
    pub(super) busy_label: Option<String>,
    pub(super) dev_pack_status: Option<StudyDevPackStatus>,
    pub(super) dock: StudyEditorDock,
    pub(super) width: f32,
    pub(super) height: f32,
    pub(super) maximized: bool,
    pub(super) view_flags: EditorViewFlags,
    pub(super) popover: StudyEditorPopover,
    pub(super) drawer: StudyEditorDrawer,
    pub(super) strategy_subtab: StrategyTesterSubtab,
    pub(super) strategy_report_key: Option<StrategyReportKey>,
    pub(super) strategy_equity_chart: Entity<aeris_chart_integration::GeneralCurveChart>,
    pub(super) strategy_drawdown_chart: Entity<aeris_chart_integration::GeneralCurveChart>,
    pub(super) font_size: f32,
    pub(super) active_job_id: u64,
    pub(super) active_task: Option<gpui::Task<()>>,
    pub(super) probe_task: Option<gpui::Task<()>>,
    pub(super) telemetry_sink: WasmStudyTelemetrySink,
    pub(super) preview_telemetry: Option<WasmStudyTelemetry>,
    pub(super) publish_dialog: Option<StudyPublishDialogState>,
    pub(super) published_scripts: Vec<aeris_account_runtime::CloudScriptSummary>,
    published_task: Option<gpui::Task<()>>,
}

struct ChartBuildTarget {
    identifier: String,
    revision: u32,
    spec: study_editor_store::ParsedStudySpec,
}

enum ChartBuild {
    Built(CompiledStudyArtifact),
    Fallback(CompiledWasmStudy),
}

struct LoadedStudyLibrary {
    library: StudyProjectLibrary,
    warnings: Vec<String>,
    created_default: bool,
}

impl LoadedStudyLibrary {
    fn load(store: &StudyProjectStore) -> Self {
        let (mut library, mut warnings) = store.load_library();
        let mut created_default = false;
        if library.is_empty()
            && let Ok(project) = library.create_from_template(
                "user.my_study",
                "My Study",
                StudyProjectTemplate::StatelessOverlay,
            )
        {
            match store.save_project(project) {
                Ok(()) => created_default = true,
                Err(error) => warnings.push(format!("Default script save failed: {error:?}")),
            }
        }
        Self {
            library,
            warnings,
            created_default,
        }
    }
}

impl StudyEditorDialogState {
    fn load_published(
        client: aeris_account_runtime::CommunityScriptsClient,
        cx: &mut Context<TerminalApp>,
    ) -> gpui::Task<()> {
        cx.spawn(async move |surface, cx| {
            let mine = cx
                .background_executor()
                .spawn(async move {
                    client.list_mine().unwrap_or_else(|error| {
                        diagnostic!("Published scripts could not be listed: {error}");
                        Vec::new()
                    })
                })
                .await;
            if let Err(error) = surface.update(cx, |surface, surface_cx| {
                if let Some(dialog) = surface.study_editor.as_mut() {
                    dialog.published_scripts = mine;
                    dialog.published_task = None;
                    surface_cx.notify();
                }
            }) && surface.upgrade().is_some()
            {
                diagnostic!("Study editor could not receive published scripts: {error}");
            }
        })
    }

    pub(super) fn open(
        data_root: &std::path::Path,
        theme: &AerisTheme,
        window: &mut Window,
        cx: &mut Context<TerminalApp>,
    ) -> Self {
        Self::open_for_project(data_root, None, theme, window, cx)
    }

    fn spawn_initial_load_and_probe(
        store: StudyProjectStore,
        requested_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<TerminalApp>,
    ) -> gpui::Task<()> {
        let load_store = store.clone();
        let probe_store = store;
        cx.spawn_in(window, async move |surface, cx| {
            let loaded = cx
                .background_executor()
                .spawn(async move { LoadedStudyLibrary::load(&load_store) })
                .await;
            if surface
                .update_in(cx, |surface, window, surface_cx| {
                    Self::adopt_loaded_library(
                        surface,
                        loaded,
                        requested_id.as_deref(),
                        window,
                        surface_cx,
                    );
                })
                .is_err()
            {
                return;
            }

            let status = cx
                .background_executor()
                .spawn(async move {
                    let status = probe_study_dev_pack();
                    if let StudyDevPackStatus::Ready { rustc_version, .. }
                    | StudyDevPackStatus::MissingSandboxTarget { rustc_version, .. } = &status
                    {
                        probe_store.prune_stale_artifact_cache(rustc_version);
                    }
                    status
                })
                .await;
            if let Err(error) = surface.update(cx, |surface, surface_cx| {
                if let Some(dialog) = surface.study_editor.as_mut() {
                    dialog.dev_pack_status = Some(status);
                    dialog.probe_task = None;
                    surface_cx.notify();
                }
            }) && surface.upgrade().is_some()
            {
                diagnostic!("Study editor could not receive the toolchain status: {error}");
            }
        })
    }

    /// Selects the requested project when present and ties the cloud listing to this editor.
    fn adopt_loaded_library(
        surface: &mut TerminalApp,
        loaded: LoadedStudyLibrary,
        requested_id: Option<&str>,
        window: &mut Window,
        cx: &mut Context<TerminalApp>,
    ) {
        let LoadedStudyLibrary {
            library,
            warnings,
            created_default,
        } = loaded;
        let selected_id = requested_id
            .filter(|id| library.get(id).is_some())
            .map(str::to_string)
            .or_else(|| {
                library
                    .iter()
                    .next()
                    .map(|project| project.manifest.identifier.clone())
            });
        let initial_source = selected_id
            .as_deref()
            .and_then(|id| library.get(id))
            .map_or_default(|project| project.source.clone());
        let cloud_fetch = surface
            .lifecycle
            .account_service()
            .is_authenticated()
            .then(|| surface.lifecycle.community_scripts().clone());
        let Some(dialog) = surface.study_editor.as_mut() else {
            return;
        };
        dialog.library = library;
        dialog.selected_id = selected_id;
        dialog.published_task = cloud_fetch.map(|client| Self::load_published(client, cx));
        dialog.status_message = Some(if warnings.is_empty() {
            "Ready".to_string()
        } else {
            warnings.join(" · ")
        });
        dialog.refresh_live_diagnostics(&initial_source);
        if !initial_source.is_empty() {
            let source_input = dialog.source_input.clone();
            source_input.update(cx, |input, input_cx| {
                input.set_value(initial_source, window, input_cx);
            });
        }
        if created_default {
            surface.refresh_active_surface_user_scripts(cx);
        }
        cx.notify();
    }

    fn source_editor(
        window: &mut Window,
        cx: &mut Context<TerminalApp>,
    ) -> (Entity<TextareaState>, gpui::Subscription) {
        let source_input = cx.new(|input_cx| {
            TextareaState::new(window, input_cx).placeholder("// Rust study source")
        });
        source_input.update(cx, |input, input_cx| {
            input.set_code_editor(true);
            input.set_soft_wrap(false, window, input_cx);
        });
        let source_subscription = cx.subscribe(&source_input, |surface, input, event, cx| {
            if matches!(event, gpui_base::input::InputEvent::Change) {
                let source = input.read(cx).value().to_string();
                let cursor = input.read(cx).cursor();
                if let Some(dialog) = surface.study_editor.as_mut() {
                    dialog.on_source_changed(&source, cursor);
                    cx.notify();
                }
            }
        });
        (source_input, source_subscription)
    }

    pub(super) fn open_for_project(
        data_root: &std::path::Path,
        initial_project_id: Option<&str>,
        theme: &AerisTheme,
        window: &mut Window,
        cx: &mut Context<TerminalApp>,
    ) -> Self {
        let store = StudyProjectStore::new(data_root);
        let new_id_input =
            cx.new(|input_cx| InputState::new(window, input_cx).placeholder("user.my_study"));
        let search_input =
            cx.new(|input_cx| InputState::new(window, input_cx).placeholder("Find in code..."));
        let (source_input, source_subscription) = Self::source_editor(window, cx);
        let diagnostics_handle: Arc<Mutex<Vec<StudyDiagnostic>>> = Arc::new(Mutex::new(Vec::new()));
        let highlighter_cache = RefCell::new((
            highlighter_theme_key(theme),
            rust_syntax_highlighter_with_diagnostics(theme, Arc::clone(&diagnostics_handle)),
        ));

        // Load project library and probe rustc asynchronously off the GPUI thread so opening the
        // Study Editor never stalls the live chart.
        let probe_task = Self::spawn_initial_load_and_probe(
            store.clone(),
            initial_project_id.map(str::to_string),
            window,
            cx,
        );

        let strategy_equity_chart = empty_curve_chart("Equity", theme.colors.positive, theme, cx);
        let strategy_drawdown_chart =
            empty_curve_chart("Drawdown %", theme.colors.danger, theme, cx);

        Self {
            store,
            library: StudyProjectLibrary::new(),
            selected_id: None,
            new_id_input,
            search_input,
            source_input,
            highlighter_cache,
            diagnostics: Vec::new(),
            live_diagnostics: Vec::new(),
            diagnostics_handle,
            autocomplete_items: Vec::new(),
            autocomplete_selection: 0,
            autocomplete_prefix_start: 0,
            autocomplete_prefix_end: 0,
            hover_info: None,
            _source_subscription: source_subscription,
            status_message: Some("Loading scripts...".to_string()),
            busy_label: None,
            dev_pack_status: None,
            dock: StudyEditorDock::Floating,
            width: 720.0,
            height: 340.0,
            maximized: false,
            view_flags: EditorViewFlags::default_enabled(),
            popover: StudyEditorPopover::None,
            drawer: StudyEditorDrawer::Closed,
            strategy_subtab: StrategyTesterSubtab::Overview,
            strategy_report_key: None,
            strategy_equity_chart,
            strategy_drawdown_chart,
            font_size: 13.0,
            active_job_id: 0,
            active_task: None,
            probe_task: Some(probe_task),
            telemetry_sink: Arc::new(Mutex::new(None)),
            preview_telemetry: None,
            publish_dialog: None,
            published_scripts: Vec::new(),
            published_task: None,
        }
    }

    fn sync_diagnostics_handle(&self) {
        if let Ok(mut guard) = self.diagnostics_handle.lock() {
            let mut merged = self.diagnostics.clone();
            for diag in &self.live_diagnostics {
                if !merged
                    .iter()
                    .any(|existing| existing.line == diag.line && existing.message == diag.message)
                {
                    merged.push(diag.clone());
                }
            }
            *guard = merged;
        }
    }

    fn refresh_live_diagnostics(&mut self, source: &str) {
        let mut live = validate_study_source_static(source);
        let (_, directive_diags) = parse_study_source_spec_with_diagnostics(source, "");
        for d in directive_diags {
            if !live
                .iter()
                .any(|existing| existing.line == d.line && existing.message == d.message)
            {
                live.push(d);
            }
        }
        self.live_diagnostics = live;
        self.sync_diagnostics_handle();
    }

    fn on_source_changed(&mut self, source: &str, cursor: usize) {
        self.refresh_live_diagnostics(source);
        self.hover_info = None;
        if let Some((start, prefix)) = completion_prefix_at_cursor(source, cursor) {
            let matches = matching_completions(&prefix, 8);
            self.autocomplete_items = matches;
            self.autocomplete_selection = 0;
            self.autocomplete_prefix_start = start;
            self.autocomplete_prefix_end = cursor;
        } else {
            self.autocomplete_items.clear();
            self.autocomplete_selection = 0;
        }
    }

    pub(super) fn accept_autocomplete(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<TerminalApp>,
    ) -> bool {
        let Some(item) = self.autocomplete_items.get(index).copied() else {
            return false;
        };
        let start = self.autocomplete_prefix_start;
        let end = self.autocomplete_prefix_end;
        self.autocomplete_items.clear();
        self.autocomplete_selection = 0;
        self.source_input.update(cx, |input, input_cx| {
            let len = input.value().len();
            let s = start.min(len);
            let e = end.min(len).max(s);
            input.select_byte_range(s, e, window, input_cx);
            input.insert(item.insert, window, input_cx);
        });
        true
    }

    pub(super) fn select_project(
        &mut self,
        identifier: String,
        window: &mut Window,
        cx: &mut Context<TerminalApp>,
    ) {
        let Some(project) = self.library.get(&identifier) else {
            return;
        };
        let source = project.source.clone();
        self.diagnostics = project.diagnostics.clone();
        self.refresh_live_diagnostics(&source);
        self.autocomplete_items.clear();
        self.hover_info = None;
        self.selected_id = Some(identifier);
        self.status_message = None;
        self.source_input.update(cx, |input, input_cx| {
            input.set_value(source, window, input_cx);
        });
    }

    pub(super) fn create_from_template(
        &mut self,
        template: StudyProjectTemplate,
        window: &mut Window,
        cx: &mut Context<TerminalApp>,
    ) {
        let raw_id = self.new_id_input.read(cx).value().trim().to_string();
        let identifier = if raw_id.is_empty() {
            let mut n = self.library.len() + 1;
            loop {
                let candidate = format!("user.study_{n}");
                if self.library.get(&candidate).is_none() {
                    break candidate;
                }
                n += 1;
            }
        } else {
            raw_id
        };
        let display_name = identifier
            .rsplit('.')
            .next()
            .unwrap_or(&identifier)
            .replace('_', " ");
        match self
            .library
            .create_from_template(&identifier, &display_name, template)
        {
            Ok(project) => {
                let project_clone = project.clone();
                let source = project.source.clone();
                let save_store = self.store.clone();
                let id_for_status = identifier.clone();
                self.selected_id = Some(identifier.clone());
                self.diagnostics.clear();
                self.refresh_live_diagnostics(&source);
                self.status_message = Some(format!("Created `{identifier}`"));
                self.new_id_input.update(cx, |input, input_cx| {
                    input.set_value(String::new(), window, input_cx);
                });
                self.source_input.update(cx, |input, input_cx| {
                    input.set_value(source, window, input_cx);
                });
                cx.spawn(async move |surface, cx| {
                    let res = cx
                        .background_executor()
                        .spawn(async move { save_store.save_project(&project_clone) })
                        .await;
                    let _ = surface
                        .update(cx, |surface, surface_cx| {
                            if let Err(err) = res
                                && let Some(dialog) = surface.study_editor.as_mut()
                            {
                                dialog.status_message =
                                    Some(format!("Save `{id_for_status}` failed: {err}"));
                            }
                            surface.refresh_active_surface_user_scripts(surface_cx);
                            surface_cx.notify();
                        })
                        .ok();
                })
                .detach();
            }
            Err(error) => {
                self.status_message = Some(format!("Create failed: {error:?}"));
            }
        }
    }

    pub(super) fn format_current_source(
        &mut self,
        window: &mut Window,
        cx: &mut Context<TerminalApp>,
    ) {
        let current = self.source_input.read(cx).value().to_string();
        let target_id = self.selected_id.clone();
        self.status_message = Some("Formatting Rust study source...".to_string());
        cx.spawn_in(window, async move |surface, cx| {
            let formatted = cx
                .background_executor()
                .spawn(async move { format_study_source(&current) })
                .await;
            let _ = surface
                .update_in(cx, |surface, window, surface_cx| {
                    let src_ent = surface
                        .study_editor
                        .as_ref()
                        .and_then(|d| (d.selected_id == target_id).then(|| d.source_input.clone()));
                    if let Some(src_ent) = src_ent {
                        src_ent.update(surface_cx, |input, input_cx| {
                            input.set_value(formatted, window, input_cx);
                        });
                        if let Some(dialog) = surface.study_editor.as_mut() {
                            dialog.status_message = Some("Formatted Rust study source".to_string());
                        }
                        surface_cx.notify();
                    }
                })
                .ok();
        })
        .detach();
    }

    pub(super) fn save_current_snapshot(&mut self, cx: &mut Context<TerminalApp>) {
        let Some(identifier) = self.selected_id.clone() else {
            return;
        };
        let source = self.source_input.read(cx).value().to_string();
        let store = self.store.clone();
        self.status_message = Some("Saving snapshot...".to_string());
        cx.spawn(async move |surface, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { store.save_history_snapshot(&identifier, &source) })
                .await;
            let _ = surface
                .update(cx, |surface, surface_cx| {
                    if let Some(dialog) = surface.study_editor.as_mut() {
                        dialog.status_message = match res {
                            Ok(name) => Some(format!("Saved snapshot `{name}`")),
                            Err(err) => Some(err),
                        };
                        surface_cx.notify();
                    }
                })
                .ok();
        })
        .detach();
    }

    pub(super) fn restore_latest_snapshot(
        &mut self,
        window: &mut Window,
        cx: &mut Context<TerminalApp>,
    ) {
        let Some(identifier) = self.selected_id.clone() else {
            return;
        };
        let store = self.store.clone();
        self.status_message = Some("Loading latest snapshot...".to_string());
        cx.spawn_in(window, async move |surface, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let snapshots = store.list_history_snapshots(&identifier);
                    let Some(latest) = snapshots.first().cloned() else {
                        return Ok(None);
                    };
                    store
                        .load_history_snapshot(&identifier, &latest)
                        .map(|src| Some((latest, src)))
                })
                .await;
            let _ = surface
                .update_in(cx, |surface, window, surface_cx| match res {
                    Ok(Some((latest, restored))) => {
                        let src_ent = surface
                            .study_editor
                            .as_ref()
                            .map(|d| d.source_input.clone());
                        if let Some(src_ent) = src_ent {
                            src_ent.update(surface_cx, |input, input_cx| {
                                input.set_value(restored, window, input_cx);
                            });
                        }
                        if let Some(dialog) = surface.study_editor.as_mut() {
                            dialog.status_message = Some(format!("Restored snapshot `{latest}`"));
                        }
                        surface_cx.notify();
                    }
                    Ok(None) => {
                        if let Some(dialog) = surface.study_editor.as_mut() {
                            dialog.status_message =
                                Some("No saved snapshots for this script".to_string());
                            surface_cx.notify();
                        }
                    }
                    Err(err) => {
                        if let Some(dialog) = surface.study_editor.as_mut() {
                            dialog.status_message = Some(err);
                            surface_cx.notify();
                        }
                    }
                })
                .ok();
        })
        .detach();
    }

    pub(super) fn start_build_and_save(&mut self, cx: &mut Context<TerminalApp>) {
        let Some(identifier) = self.selected_id.clone() else {
            return;
        };
        let source = self.source_input.read(cx).value().to_string();
        if let Err(error) = self.library.update_source(&identifier, source.clone()) {
            self.status_message = Some(format!("Update failed: {error:?}"));
            return;
        }
        let fallback_name = self
            .library
            .get(&identifier)
            .map_or_else(|| identifier.clone(), |p| p.manifest.name.clone());
        let parsed = parse_study_source_spec(&source, &fallback_name);
        if let Err(error) = self.library.sync_manifest_metadata(
            &identifier,
            parsed.declared_title,
            parsed.short_title,
            parsed.script_version,
            parsed.kind,
        ) {
            self.status_message = Some(format!("Metadata sync failed: {error:?}"));
        }
        let project_snapshot = self.library.get(&identifier).cloned();

        cancel_active_study_build();
        self.active_job_id = self.active_job_id.wrapping_add(1);
        let job_id = self.active_job_id;
        self.busy_label = Some(format!("Compiling `{identifier}` to WASM..."));
        self.status_message = None;

        let store_clone = self.store.clone();
        self.active_task = Some(cx.spawn(async move |surface, cx| {
            let build_result = cx
                .background_executor()
                .spawn(async move {
                    if let Some(project) = project_snapshot {
                        let _ = store_clone.save_project(&project).ok();
                    }
                    compile_study_source_to_wasm_superseding(&source, Some(&store_clone))
                })
                .await;
            let _ = surface
                .update(cx, |surface, surface_cx| {
                    if let Some(dialog) = surface.study_editor.as_mut() {
                        if dialog.active_job_id != job_id {
                            return;
                        }
                        dialog.busy_label = None;
                        dialog.active_task = None;
                        dialog.finish_build_and_save(&identifier, build_result, surface_cx);
                        if !dialog.diagnostics.is_empty() {
                            dialog.drawer = StudyEditorDrawer::Open(StudyEditorBottomTab::Console);
                        }
                        surface_cx.notify();
                    }
                })
                .ok();
        }));
    }

    fn accept_build(
        &mut self,
        identifier: &str,
        artifact: CompiledStudyArtifact,
        cx: &mut Context<TerminalApp>,
    ) -> Option<(u32, CompiledWasmStudy)> {
        self.diagnostics.clear();
        self.sync_diagnostics_handle();
        if let Err(error) = self.library.record_build_success(
            identifier,
            artifact.source_sha256.clone(),
            artifact.artifact_sha256,
        ) {
            self.status_message = Some(format!("Build metadata update failed: {error:?}"));
            cx.notify();
            return None;
        }
        let project = self.library.get(identifier)?.clone();
        let revision = project.manifest.implementation_revision;
        let editor = self.source_input.entity_id();
        let job = self.active_job_id;
        let store = self.store.clone();

        let identifier_for_status = identifier.to_string();
        let src_sha = artifact.source_sha256;
        let toolchain_id = artifact.toolchain_identity;
        let wasm_bytes = artifact.wasm_bytes;
        cx.spawn(async move |surface, cx| {
            let save_res = cx
                .background_executor()
                .spawn(async move {
                    store.save_last_good_wasm(
                        &project.manifest.identifier,
                        &src_sha,
                        &toolchain_id,
                        &wasm_bytes,
                    )?;
                    store.save_project(&project)
                })
                .await;
            drop(surface.update(cx, |surface, surface_cx| {
                if let Err(error) = save_res {
                    if let Some(dialog) = surface.study_editor.as_mut()
                        && dialog.source_input.entity_id() == editor
                        && dialog.active_job_id == job
                        && dialog.selected_id.as_deref() == Some(identifier_for_status.as_str())
                    {
                        dialog.status_message = Some(error);
                    } else {
                        diagnostic!("Study build could not be saved: {error}");
                    }
                }
                surface.refresh_active_surface_user_scripts(surface_cx);
                surface_cx.notify();
            }));
        })
        .detach();
        Some((revision, artifact.compiled))
    }

    fn finish_build_and_save(
        &mut self,
        identifier: &str,
        result: Result<CompiledStudyArtifact, Vec<StudyDiagnostic>>,
        cx: &mut Context<TerminalApp>,
    ) {
        match result {
            Ok(artifact) => {
                let kib = artifact.wasm_bytes.len().div_ceil(1024);
                let sha_short = artifact.artifact_sha256[..12].to_string();
                self.status_message = Some(format!("Built WASM ({kib} KiB · {sha_short})"));
                drop(self.accept_build(identifier, artifact, cx));
            }
            Err(diagnostics) => {
                self.diagnostics.clone_from(&diagnostics);
                self.sync_diagnostics_handle();
                let _ = self
                    .library
                    .record_build_failure(identifier, diagnostics)
                    .ok();
                if let Some(project) = self.library.get(identifier).cloned() {
                    let store = self.store.clone();
                    cx.background_executor()
                        .spawn(async move {
                            let _ = store.save_project(&project).ok();
                        })
                        .detach();
                }
                self.status_message = Some(format!(
                    "Build failed ({} diagnostic(s)); last-good artifact preserved",
                    self.diagnostics.len()
                ));
            }
        }
    }

    pub(super) fn start_preview_test(&mut self, cx: &mut Context<TerminalApp>) {
        if self.selected_id.is_none() {
            return;
        }
        let source = self.source_input.read(cx).value().to_string();
        cancel_active_study_build();
        self.active_job_id = self.active_job_id.wrapping_add(1);
        let job_id = self.active_job_id;
        self.busy_label = Some("Compiling & running WASM preview...".to_string());
        self.status_message = None;

        self.active_task = Some(cx.spawn(async move |surface, cx| {
            let (diagnostics, summary, telemetry) =
                cx.background_executor()
                    .spawn(async move {
                        run_offline_preview_check(&source, PreviewFixturePreset::Uptrend)
                    })
                    .await;
            let _ = surface
                .update(cx, |surface, surface_cx| {
                    if let Some(dialog) = surface.study_editor.as_mut() {
                        if dialog.active_job_id != job_id {
                            return;
                        }
                        let has_strategy = telemetry
                            .as_ref()
                            .is_some_and(|t| t.strategy_report.is_some());
                        let has_console_output = telemetry
                            .as_ref()
                            .is_some_and(|t| !t.logs.is_empty() || t.strategy_report.is_some());
                        dialog.busy_label = None;
                        dialog.active_task = None;
                        dialog.drawer = if !diagnostics.is_empty() {
                            StudyEditorDrawer::Open(StudyEditorBottomTab::Console)
                        } else if has_strategy {
                            StudyEditorDrawer::Open(StudyEditorBottomTab::StrategyTester)
                        } else if has_console_output {
                            StudyEditorDrawer::Open(StudyEditorBottomTab::Console)
                        } else {
                            StudyEditorDrawer::Closed
                        };
                        dialog.diagnostics = diagnostics;
                        dialog.sync_diagnostics_handle();
                        dialog.preview_telemetry = telemetry;
                        dialog.status_message = Some(summary);
                        surface.sync_strategy_tester_charts(true, surface_cx);
                        surface_cx.notify();
                    }
                })
                .ok();
        }));
    }

    pub(super) fn start_build_for_chart(&mut self, cx: &mut Context<TerminalApp>) {
        let Some(identifier) = self.selected_id.clone() else {
            return;
        };
        let source = self.source_input.read(cx).value().to_string();
        if let Err(error) = self.library.update_source(&identifier, source.clone()) {
            self.status_message = Some(format!("Update failed: {error:?}"));
            return;
        }
        let (display_name, revision) = self.library.get(&identifier).map_or_else(
            || (identifier.clone(), 1),
            |p| (p.manifest.name.clone(), p.manifest.implementation_revision),
        );
        let spec = parse_study_source_spec(&source, &display_name);
        if let Err(error) = self.library.sync_manifest_metadata(
            &identifier,
            spec.declared_title.clone(),
            spec.short_title.clone(),
            spec.script_version,
            spec.kind,
        ) {
            self.status_message = Some(format!("Metadata sync failed: {error:?}"));
        }
        let project_snapshot = self.library.get(&identifier).cloned();

        cancel_active_study_build();
        self.active_job_id = self.active_job_id.wrapping_add(1);
        let job_id = self.active_job_id;
        self.busy_label = Some(format!("Building `{identifier}` for chart..."));
        self.status_message = None;
        let fallback_store = self.store.clone();
        let bg_id = identifier.clone();

        self.active_task = Some(cx.spawn(async move |surface, cx| {
            let outcome = cx
                .background_executor()
                .spawn(async move {
                    if let Some(project) = project_snapshot
                        && let Err(error) = fallback_store.save_project(&project)
                    {
                        diagnostic!("Study source save before chart build failed: {error}");
                    }
                    Self::compile_for_chart(&fallback_store, &bg_id, &source)
                })
                .await;

            drop(surface.update(cx, |surface, surface_cx| {
                Self::finish_chart_build(
                    surface,
                    job_id,
                    ChartBuildTarget {
                        identifier,
                        revision,
                        spec,
                    },
                    outcome,
                    surface_cx,
                );
            }));
        }));
    }

    fn compile_for_chart(
        store: &StudyProjectStore,
        identifier: &str,
        source: &str,
    ) -> Result<ChartBuild, Vec<StudyDiagnostic>> {
        let diagnostics = match compile_study_source_to_wasm_superseding(source, Some(store)) {
            Ok(artifact) => return Ok(ChartBuild::Built(artifact)),
            Err(diagnostics) => diagnostics,
        };
        let bytes = match store.load_last_good_wasm(identifier) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => return Err(diagnostics),
            Err(error) => {
                diagnostic!("Last working study could not be read: {error}");
                return Err(diagnostics);
            }
        };
        CompiledWasmStudy::from_bytes(&bytes, StudySandboxLimits::default())
            .map(ChartBuild::Fallback)
            .map_err(|error| {
                diagnostic!("Last working study could not be loaded: {error:?}");
                diagnostics
            })
    }

    fn finish_chart_build(
        surface: &mut TerminalApp,
        job_id: u64,
        target: ChartBuildTarget,
        outcome: Result<ChartBuild, Vec<StudyDiagnostic>>,
        surface_cx: &mut Context<TerminalApp>,
    ) {
        let ChartBuildTarget {
            identifier,
            revision,
            spec,
        } = target;
        let Some(dialog) = surface.study_editor.as_mut() else {
            return;
        };
        if dialog.active_job_id != job_id {
            return;
        }
        dialog.busy_label = None;
        dialog.active_task = None;
        let (attach_revision, compiled) = match outcome {
            Ok(ChartBuild::Built(artifact)) => {
                let Some(accepted) = dialog.accept_build(&identifier, artifact, surface_cx) else {
                    return;
                };
                accepted
            }
            Ok(ChartBuild::Fallback(compiled)) => (revision, compiled),
            Err(diagnostics) => {
                let count = diagnostics.len();
                dialog.diagnostics = diagnostics;
                dialog.sync_diagnostics_handle();
                dialog.drawer = StudyEditorDrawer::Open(StudyEditorBottomTab::Console);
                dialog.status_message = Some(format!(
                    "Build failed ({count} diagnostic(s)) and no last-good WASM exists"
                ));
                surface_cx.notify();
                return;
            }
        };
        dialog.preview_telemetry = None;
        if let Ok(mut guard) = dialog.telemetry_sink.lock() {
            *guard = None;
        }
        let telemetry_sink = Arc::clone(&dialog.telemetry_sink);
        surface.refresh_active_surface_user_scripts(surface_cx);
        surface.attach_compiled_wasm_study_to_chart(
            &identifier,
            attach_revision,
            super::workspace_surface::CachedUserWasmStudy {
                spec,
                compiled,
                telemetry_sink: Some(telemetry_sink),
            },
            surface_cx,
        );
    }

    pub(super) fn revert_to_last_good(
        &mut self,
        window: &mut Window,
        cx: &mut Context<TerminalApp>,
    ) {
        let Some(identifier) = self.selected_id.clone() else {
            return;
        };
        match self.library.revert_to_last_good(&identifier) {
            Ok(()) => {
                let restored = self
                    .library
                    .get(&identifier)
                    .map_or_default(|project| project.source.clone());
                if let Some(project) = self.library.get(&identifier).cloned() {
                    let store = self.store.clone();
                    cx.background_executor()
                        .spawn(async move {
                            let _ = store.save_project(&project).ok();
                        })
                        .detach();
                }
                self.diagnostics.clear();
                self.refresh_live_diagnostics(&restored);
                self.status_message = Some("Reverted to last known good source".to_string());
                self.source_input.update(cx, |input, input_cx| {
                    input.set_value(restored, window, input_cx);
                });
            }
            Err(error) => {
                self.status_message = Some(format!("Revert unavailable: {error:?}"));
            }
        }
    }

    pub(super) fn delete_selected(&mut self, window: &mut Window, cx: &mut Context<TerminalApp>) {
        let Some(identifier) = self.selected_id.clone() else {
            return;
        };
        let _ = self.library.delete(&identifier);
        let store = self.store.clone();
        let del_id = identifier.clone();
        cx.spawn(async move |surface, cx| {
            cx.background_executor()
                .spawn(async move {
                    let _ = store.delete_project(&del_id).ok();
                })
                .await;
            let _ = surface
                .update(cx, |surface, surface_cx| {
                    surface.refresh_active_surface_user_scripts(surface_cx);
                })
                .ok();
        })
        .detach();
        let next_id = self
            .library
            .iter()
            .next()
            .map(|project| project.manifest.identifier.clone());
        self.selected_id.clone_from(&next_id);
        self.diagnostics.clear();
        self.status_message = Some(format!("Removed `{identifier}`"));
        let next_source = next_id
            .as_deref()
            .and_then(|id| self.library.get(id))
            .map_or_default(|project| project.source.clone());
        self.refresh_live_diagnostics(&next_source);
        self.source_input.update(cx, |input, input_cx| {
            input.set_value(next_source, window, input_cx);
        });
    }

    pub(super) fn duplicate_selected(
        &mut self,
        window: &mut Window,
        cx: &mut Context<TerminalApp>,
    ) {
        let Some(source_id) = self.selected_id.clone() else {
            return;
        };
        let mut n = self.library.len() + 1;
        let new_id = loop {
            let candidate = format!("{source_id}_copy_{n}");
            if self.library.get(&candidate).is_none() {
                break candidate;
            }
            n += 1;
        };
        let new_name = new_id
            .rsplit('.')
            .next()
            .unwrap_or(&new_id)
            .replace('_', " ");
        match self.library.duplicate(&source_id, &new_id, &new_name) {
            Ok(project) => {
                let project_clone = project.clone();
                let source = project.source.clone();
                let store = self.store.clone();
                let id_for_status = new_id.clone();
                self.selected_id = Some(new_id.clone());
                self.diagnostics.clear();
                self.refresh_live_diagnostics(&source);
                self.status_message = Some(format!("Duplicated to `{new_id}`"));
                self.source_input.update(cx, |input, input_cx| {
                    input.set_value(source, window, input_cx);
                });
                cx.spawn(async move |surface, cx| {
                    let save_res = cx
                        .background_executor()
                        .spawn(async move { store.save_project(&project_clone) })
                        .await;
                    let _ = surface
                        .update(cx, |surface, surface_cx| {
                            if let Err(err) = save_res
                                && let Some(dialog) = surface.study_editor.as_mut()
                            {
                                dialog.status_message =
                                    Some(format!("Save `{id_for_status}` failed: {err}"));
                            }
                            surface.refresh_active_surface_user_scripts(surface_cx);
                            surface_cx.notify();
                        })
                        .ok();
                })
                .detach();
            }
            Err(error) => {
                self.status_message = Some(format!("Duplicate failed: {error:?}"));
            }
        }
    }

    pub(super) fn export_selected_bundle(&mut self, cx: &mut Context<TerminalApp>) {
        let Some(identifier) = self.selected_id.as_deref() else {
            return;
        };
        let Some(project) = self.library.get(identifier) else {
            return;
        };
        match export_project_bundle_json(project) {
            Ok(json) => {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(json));
                self.status_message = Some(format!("Copied `{identifier}` bundle to clipboard"));
            }
            Err(error) => {
                self.status_message = Some(format!("Export failed: {error}"));
            }
        }
    }

    pub(super) fn insert_snippet(
        &mut self,
        snippet: &'static str,
        doc: &'static str,
        window: &mut Window,
        cx: &mut Context<TerminalApp>,
    ) {
        if self.selected_id.is_none() {
            return;
        }
        self.source_input.update(cx, |input, input_cx| {
            input.insert(snippet, window, input_cx);
        });
        self.status_message = Some(format!("Inserted snippet: {doc}"));
    }

    pub(super) fn find_next_in_source(
        &mut self,
        window: &mut Window,
        cx: &mut Context<TerminalApp>,
    ) {
        let query = self.search_input.read(cx).value().to_string();
        if query.is_empty() {
            return;
        }
        let source = self.source_input.read(cx).value().to_string();
        let cursor = self.source_input.read(cx).cursor().min(source.len());
        let found = source[cursor..]
            .find(&query)
            .map(|rel| cursor + rel)
            .or_else(|| source.find(&query));
        if let Some(start) = found {
            let end = start + query.len();
            self.source_input.update(cx, |input, input_cx| {
                input.select_byte_range(start, end, window, input_cx);
            });
            self.status_message = Some(format!("Found `{query}`"));
        } else {
            self.status_message = Some(format!("`{query}` not found"));
        }
    }

    pub(super) fn jump_to_diagnostic(
        &mut self,
        line: u32,
        column: u32,
        window: &mut Window,
        cx: &mut Context<TerminalApp>,
    ) {
        let source = self.source_input.read(cx).value().to_string();
        let (start, end) = line_column_to_byte_range(&source, line, column);
        self.source_input.update(cx, |input, input_cx| {
            input.select_byte_range(start, end, window, input_cx);
        });
    }

    pub(super) fn start_install_rust_dev_pack(&mut self, cx: &mut Context<TerminalApp>) {
        self.busy_label =
            Some("Installing minimal Rust + WASM Dev Pack (~20s, runs locally)...".to_string());
        self.status_message = None;
        self.probe_task = Some(cx.spawn(async move |surface, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { install_rust_dev_pack() })
                .await;
            let _ = surface
                .update(cx, |surface, surface_cx| {
                    let notice = if let Some(dialog) = surface.study_editor.as_mut() {
                        dialog.busy_label = None;
                        dialog.probe_task = None;
                        match result {
                            Ok(status) => {
                                let notice = toolchain_verification_notice(
                                    surface_cx.entity_id().as_u64(),
                                    &status,
                                    0,
                                );
                                dialog.dev_pack_status = Some(status);
                                dialog.status_message = Some(
                                    "Rust + WASM Dev Pack installed and ready — no restart needed"
                                        .to_string(),
                                );
                                Some(notice)
                            }
                            Err(error) => {
                                let detail = error.clone();
                                dialog.status_message = Some(error);
                                dialog.drawer =
                                    StudyEditorDrawer::Open(StudyEditorBottomTab::Console);
                                Some(toolchain_failure_notice(
                                    surface_cx.entity_id().as_u64(),
                                    "Rust Dev Pack install failed",
                                    detail,
                                ))
                            }
                        }
                    } else {
                        None
                    };
                    if let Some(notice) = notice {
                        surface.post_study_editor_notice(notice);
                        surface_cx.notify();
                    }
                })
                .ok();
        }));
    }

    pub(super) fn start_install_dev_pack_target(&mut self, cx: &mut Context<TerminalApp>) {
        self.busy_label = Some("Installing `wasm32-unknown-unknown` target...".to_string());
        self.probe_task = Some(cx.spawn(async move |surface, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { install_wasm_sandbox_target() })
                .await;
            let _ = surface
                .update(cx, |surface, surface_cx| {
                    let notice = if let Some(dialog) = surface.study_editor.as_mut() {
                        dialog.busy_label = None;
                        dialog.probe_task = None;
                        match result {
                            Ok(status) => {
                                let notice = toolchain_verification_notice(
                                    surface_cx.entity_id().as_u64(),
                                    &status,
                                    0,
                                );
                                dialog.dev_pack_status = Some(status);
                                dialog.status_message = Some(
                                    "Installed `wasm32-unknown-unknown` sandbox target".to_string(),
                                );
                                Some(notice)
                            }
                            Err(error) => {
                                let detail = error.clone();
                                dialog.status_message = Some(error);
                                dialog.drawer =
                                    StudyEditorDrawer::Open(StudyEditorBottomTab::Console);
                                Some(toolchain_failure_notice(
                                    surface_cx.entity_id().as_u64(),
                                    "WASM target install failed",
                                    detail,
                                ))
                            }
                        }
                    } else {
                        None
                    };
                    if let Some(notice) = notice {
                        surface.post_study_editor_notice(notice);
                        surface_cx.notify();
                    }
                })
                .ok();
        }));
    }

    pub(super) fn start_clean_dev_pack_cache(&mut self, cx: &mut Context<TerminalApp>) {
        self.busy_label = Some("Re-checking Rust Dev Pack...".to_string());
        let store = self.store.clone();
        self.probe_task = Some(cx.spawn(async move |surface, cx| {
            let (status, removed) = cx
                .background_executor()
                .spawn(async move {
                    let status = probe_study_dev_pack_fresh();
                    let host_id = match &status {
                        StudyDevPackStatus::Ready { rustc_version, .. }
                        | StudyDevPackStatus::MissingSandboxTarget { rustc_version, .. } => {
                            rustc_version.as_str()
                        }
                        StudyDevPackStatus::Unavailable => "",
                    };
                    let removed = store.prune_stale_artifact_cache(host_id);
                    (status, removed)
                })
                .await;
            let _ = surface
                .update(cx, |surface, surface_cx| {
                    let notice = if let Some(dialog) = surface.study_editor.as_mut() {
                        let notice = toolchain_verification_notice(
                            surface_cx.entity_id().as_u64(),
                            &status,
                            removed,
                        );
                        dialog.busy_label = None;
                        dialog.probe_task = None;
                        dialog.dev_pack_status = Some(status);
                        dialog.status_message = Some(notice.detail.clone());
                        Some(notice)
                    } else {
                        None
                    };
                    if let Some(notice) = notice {
                        surface.post_study_editor_notice(notice);
                        surface_cx.notify();
                    }
                })
                .ok();
        }));
    }

    pub(super) fn import_bundle_from_clipboard(
        &mut self,
        window: &mut Window,
        cx: &mut Context<TerminalApp>,
    ) {
        let Some(raw) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            self.status_message = Some("Clipboard does not contain a study bundle".to_string());
            return;
        };
        match import_project_bundle_json(&raw) {
            Ok((manifest, source)) => {
                let id = manifest.identifier.clone();
                let name = manifest.name;
                match self.library.create_from_template(
                    &id,
                    &name,
                    StudyProjectTemplate::StatelessOverlay,
                ) {
                    Ok(_) => {
                        let _ = self.library.update_source(&id, source.clone()).ok();
                        if let Some(project) = self.library.get(&id).cloned() {
                            let store = self.store.clone();
                            cx.spawn(async move |surface, cx| {
                                let save_result = cx
                                    .background_executor()
                                    .spawn(async move { store.save_project(&project) })
                                    .await;
                                if surface
                                    .update(cx, |surface, surface_cx| {
                                        if let Err(error) = save_result
                                            && let Some(dialog) = surface.study_editor.as_mut()
                                        {
                                            dialog.status_message =
                                                Some(format!("Save failed: {error:?}"));
                                        }
                                        surface.refresh_active_surface_user_scripts(surface_cx);
                                    })
                                    .is_err()
                                {}
                            })
                            .detach();
                        }
                        self.selected_id = Some(id.clone());
                        self.diagnostics.clear();
                        self.refresh_live_diagnostics(&source);
                        self.status_message = Some(format!("Imported `{id}` from clipboard"));
                        self.source_input.update(cx, |input, input_cx| {
                            input.set_value(source, window, input_cx);
                        });
                    }
                    Err(error) => {
                        self.status_message = Some(format!("Import failed: {error:?}"));
                    }
                }
            }
            Err(error) => {
                self.status_message = Some(error);
            }
        }
    }

    /// Returns a Rust syntax highlighter bound to `theme`, rebuilding it automatically
    /// whenever the user switches color themes or light/dark mode.
    pub(super) fn highlighter_for(&self, theme: &AerisTheme) -> SyntaxHighlighter {
        let key = highlighter_theme_key(theme);
        let mut cache = self.highlighter_cache.borrow_mut();
        if cache.0 != key {
            cache.0 = key;
            cache.1 = rust_syntax_highlighter_with_diagnostics(
                theme,
                Arc::clone(&self.diagnostics_handle),
            );
        }
        Arc::clone(&cache.1)
    }
}

fn menu_section_heading(title: &'static str, theme: &AerisTheme) -> AnyElement {
    div()
        .px_2()
        .pt_1()
        .pb_0p5()
        .text_xs()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(gpui_color(theme.colors.text_tertiary))
        .child(title)
        .into_any_element()
}

#[derive(Clone, Copy)]
struct EditorUi<'a> {
    app: &'a Entity<TerminalApp>,
    editor: &'a StudyEditorDialogState,
    theme: &'a AerisTheme,
}

fn editor_action_bar(
    app: &Entity<TerminalApp>,
    editor: &StudyEditorDialogState,
    theme: &AerisTheme,
    width: f32,
    cx: &App,
) -> AnyElement {
    let colors = theme.colors;
    let selected_project = editor
        .selected_id
        .as_deref()
        .and_then(|id| editor.library.get(id));
    let script_title = selected_project
        .map(|p| p.manifest.name.clone())
        .or_else(|| editor.selected_id.clone())
        .unwrap_or_else(|| "Untitled script".to_string());
    let is_dirty = selected_project.is_some_and(|p| {
        let current = editor.source_input.read(cx).value();
        let sha = super::study_editor_store::source_sha256_hex(&current);
        p.manifest.last_good_source_sha256.as_deref() != Some(sha.as_str()) || current != p.source
    });
    let ui = EditorUi { app, editor, theme };
    let publish_label = selected_project
        .and_then(|p| p.manifest.cloud.as_ref())
        .map_or_else(
            || "Publish".to_string(),
            |cloud| format!("Publish v{}", cloud.installed_version.saturating_add(1)),
        );
    let compact = width < 660.0;
    let title_width = (width - if compact { 216.0 } else { 448.0 }).clamp(64.0, 260.0);
    div()
        .h(px(48.0))
        .px_3()
        .flex_none()
        .flex()
        .items_center()
        .gap_1()
        .bg(gpui_color(colors.surface_primary))
        .child(ui.scripts_anchor(script_title, title_width))
        .child(ui.add_to_chart_button(compact))
        .child(ui.save_button(compact, is_dirty))
        .child(div().flex_1().min_w_0())
        .child(ui.publish_button(publish_label, compact))
        .child(ui.more_anchor())
        .into_any_element()
}

impl EditorUi<'_> {
    fn project_actions_disabled(self) -> bool {
        self.editor.selected_id.is_none() || self.editor.busy_label.is_some()
    }

    fn add_to_chart_button(self, compact: bool) -> Button {
        let theme = self.theme;
        let add_chart = self.app.clone();
        Button::new("study_editor_add_chart", theme)
            .variant(ButtonVariant::Ghost)
            .button_size(ButtonSize::Default)
            .icon(header_icon(HugeIcon::Play))
            .aria_label("Add to chart")
            .when(!compact, |button| button.label("Add to chart"))
            .when(compact, |button| {
                button.tooltip(TooltipSpec::new("Add to chart", theme))
            })
            .disabled(self.project_actions_disabled())
            .on_click(move |_, _, cx| {
                add_chart.update(cx, TerminalApp::add_study_editor_project_to_chart);
            })
    }

    fn save_button(self, compact: bool, is_dirty: bool) -> Button {
        let theme = self.theme;
        let save = self.app.clone();
        Button::new("study_editor_save", theme)
            .variant(ButtonVariant::Ghost)
            .button_size(ButtonSize::Default)
            .icon(header_icon(HugeIcon::CheckIcon))
            .aria_label("Save")
            .when(!compact, |button| {
                button.label(if is_dirty { "Save*" } else { "Save" })
            })
            .when(compact, |button| {
                button
                    .tooltip(TooltipSpec::new("Save", theme))
                    .selected(is_dirty)
            })
            .disabled(self.project_actions_disabled())
            .on_click(move |_, _, cx| {
                save.update(cx, TerminalApp::validate_and_save_study_editor_project);
            })
    }

    fn dev_status(self) -> Button {
        let Self { app, editor, theme } = self;
        let colors = theme.colors;
        let (dot_color, toolchain_tip) = if let Some(busy) = &editor.busy_label {
            (gpui_color(colors.primary), busy.clone())
        } else {
            match &editor.dev_pack_status {
                Some(StudyDevPackStatus::Ready { rustc_version, .. }) => (
                    gpui_color(colors.positive),
                    format!(
                        "Rust WASM toolchain ready ({rustc_version}) — click to toggle Console"
                    ),
                ),
                Some(StudyDevPackStatus::MissingSandboxTarget { .. }) => (
                    gpui_color(colors.warning),
                    "Missing wasm32-unknown-unknown target — click to inspect Console".to_string(),
                ),
                Some(StudyDevPackStatus::Unavailable) => (
                    gpui_color(colors.danger),
                    "Rust Dev Pack not installed — click to inspect Console".to_string(),
                ),
                None => (
                    gpui_color(colors.text_tertiary),
                    "Checking Rust toolchain...".to_string(),
                ),
            }
        };
        let console_app = app.clone();
        Button::new("study_editor_dev_dot", theme)
            .variant(ButtonVariant::Ghost)
            .button_size(ButtonSize::Sm)
            .aria_label(toolchain_tip.clone())
            .tooltip(TooltipSpec::new(toolchain_tip, theme).show_delay(TOOLTIP_OPEN_DELAY))
            .on_click(move |_, _, cx| {
                console_app.update(cx, TerminalApp::toggle_study_editor_console);
            })
            .leading(div().size(px(7.0)).rounded_full().bg(dot_color))
    }

    fn scripts_anchor(self, script_title: String, title_width: f32) -> MenuAnchor {
        let Self { app, editor, theme } = self;
        let colors = theme.colors;
        let scripts_open = editor.popover == StudyEditorPopover::Scripts;
        let toggle_scripts = app.clone();
        let dismiss_scripts = app.clone();
        let script_trigger = div()
            .id("study_editor_script_menu_btn")
            .h(px(32.0))
            .px_2p5()
            .max_w(px(title_width))
            .rounded(px(f32::from(
                aeris_design_system::RadiusToken::Df.logical_pixels(),
            )))
            .flex()
            .items_center()
            .gap_2()
            .bg(if scripts_open {
                gpui_color(colors.active_bg)
            } else {
                gpui::transparent_black()
            })
            .when(!scripts_open, |el| {
                el.hover(move |el| el.bg(gpui_color(colors.hover_bg)))
            })
            .text_sm()
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .text_color(gpui_color(colors.text_primary))
            .child(div().flex_1().min_w_0().truncate().child(script_title))
            .child(
                div()
                    .flex_none()
                    .text_color(gpui_color(colors.text_secondary))
                    .child(header_icon(HugeIcon::ChevronDown).with_size(px(14.0))),
            )
            .on_click(move |_, _, cx| {
                toggle_scripts.update(cx, |surface, surface_cx| {
                    surface.toggle_study_editor_popover(StudyEditorPopover::Scripts, surface_cx);
                });
                cx.stop_propagation();
            });

        MenuAnchor::new("study_editor_scripts_anchor", script_trigger)
            .menu(scripts_open.then(|| self.scripts_menu()))
            .on_dismiss(move |_, cx| {
                dismiss_scripts.update(cx, |surface, surface_cx| {
                    surface.toggle_study_editor_popover(StudyEditorPopover::None, surface_cx);
                });
            })
    }

    fn more_anchor(self) -> MenuAnchor {
        let Self { app, editor, theme } = self;
        let more_open = editor.popover == StudyEditorPopover::More;
        let toggle_more = app.clone();
        let dismiss_more = app.clone();
        let more_trigger = Button::new("study_editor_more_btn", theme)
            .variant(ButtonVariant::Ghost)
            .button_size(ButtonSize::Default)
            .icon(header_icon(HugeIcon::More))
            .aria_label("Editor options")
            .tooltip(TooltipSpec::new("Editor options", theme).show_delay(TOOLTIP_OPEN_DELAY))
            .open(more_open)
            .on_click(move |_, _, cx| {
                toggle_more.update(cx, |surface, surface_cx| {
                    surface.toggle_study_editor_popover(StudyEditorPopover::More, surface_cx);
                });
                cx.stop_propagation();
            });

        MenuAnchor::new("study_editor_more_anchor", more_trigger)
            .menu(more_open.then(|| self.more_menu()))
            .on_dismiss(move |_, cx| {
                dismiss_more.update(cx, |surface, surface_cx| {
                    surface.toggle_study_editor_popover(StudyEditorPopover::None, surface_cx);
                });
            })
    }

    fn publish_button(self, publish_label: String, compact: bool) -> Button {
        let Self { app, editor, theme } = self;
        let has_selection = editor.selected_id.is_some();
        let is_busy = editor.busy_label.is_some();
        let publish_open = editor.publish_dialog.is_some();
        let publish = app.clone();
        Button::new("study_editor_publish", theme)
            .variant(ButtonVariant::PrimaryHollow)
            .open(publish_open)
            .button_size(ButtonSize::Default)
            .icon(header_icon(HugeIcon::ArrowUp))
            .aria_label(publish_label.clone())
            .when(compact, |button| {
                button.tooltip(TooltipSpec::new(publish_label.clone(), theme))
            })
            .when(!compact, |button| button.label(publish_label))
            .disabled(!has_selection || is_busy)
            .on_click(move |_, window, cx| {
                publish.update(cx, |surface, surface_cx| {
                    surface.open_study_editor_publish_dialog(window, surface_cx);
                });
            })
    }

    fn title_bar(self) -> Div {
        let Self { editor, theme, .. } = self;
        let (icon, tip) = match editor.dock {
            StudyEditorDock::Floating => {
                (HugeIcon::SplitSideBySide, tr!(panels::STUDY_EDITOR_DOCK))
            }
            StudyEditorDock::Right | StudyEditorDock::Bottom => {
                (HugeIcon::WindowRestore, tr!(panels::STUDY_EDITOR_FLOAT))
            }
        };
        div()
            .h(px(40.0))
            .pt_1()
            .px_3()
            .flex_none()
            .flex()
            .items_center()
            .gap_1()
            .child(self.window_button(
                "study_editor_dock_toggle",
                icon,
                tip,
                TerminalApp::toggle_study_editor_dock,
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(gpui_color(theme.colors.text_primary))
                    .child(tr!(panels::STUDY_EDITOR)),
            )
            .child(self.window_controls())
    }

    fn window_controls(self) -> Div {
        let Self { app, editor, .. } = self;
        let (size_icon, size_tip) = if editor.maximized {
            (HugeIcon::WindowRestore, tr!(panels::STUDY_EDITOR_RESTORE))
        } else {
            (HugeIcon::WindowMaximize, tr!(panels::STUDY_EDITOR_EXPAND))
        };
        let hide = app.clone();
        let close = app.clone();
        div()
            .flex_none()
            .flex()
            .items_center()
            .gap_1()
            .child(self.dev_status())
            .child(
                self.control(
                    "study_editor_hide_btn",
                    HugeIcon::WindowMinimize,
                    tr!(panels::STUDY_EDITOR_HIDE),
                )
                .on_click(move |_, window, cx| {
                    hide.update(cx, |app, cx| app.hide_study_editor(window, cx));
                }),
            )
            .child(self.window_button(
                "study_editor_expand_toggle",
                size_icon,
                size_tip,
                TerminalApp::toggle_study_editor_expanded,
            ))
            .child(
                self.control(
                    "study_editor_close_btn",
                    HugeIcon::WindowClose,
                    tr!(panels::STUDY_EDITOR_CLOSE),
                )
                .on_click(move |_, window, cx| {
                    close.update(cx, |app, cx| {
                        app.close_study_editor_dialog(cx);
                        app.window.chrome_focus().focus(window, cx);
                    });
                }),
            )
    }

    fn control(
        self,
        id: &'static str,
        icon: HugeIcon,
        label: impl Into<gpui::SharedString>,
    ) -> Button {
        let label = label.into();
        Button::new(id, self.theme)
            .debug_selector(move || id.into())
            .variant(ButtonVariant::Ghost)
            .button_size(ButtonSize::Sm)
            .icon(header_icon(icon))
            .flex_none()
            .aria_label(label.clone())
            .tooltip(TooltipSpec::new(label, self.theme).show_delay(TOOLTIP_OPEN_DELAY))
    }

    fn window_button(
        self,
        id: &'static str,
        icon: HugeIcon,
        label: impl Into<gpui::SharedString>,
        action: fn(&mut TerminalApp, &mut Context<TerminalApp>),
    ) -> Button {
        let app = self.app.clone();
        self.control(id, icon, label)
            .on_click(move |_, _, cx| app.update(cx, action))
    }

    fn scripts_menu(self) -> MenuPanel {
        let Self { app, editor, theme } = self;
        let new_app = app.clone();

        let mut menu = MenuPanel::new(
            "study_editor_scripts_popover",
            MenuPlacement::Anchored {
                side: MenuSide::Below,
                align: MenuAlign::Start,
            },
            theme,
        )
        .width(px(280.0))
        .child(
            MenuRow::compact("se_menu_new_fresh", "New indicator", theme)
                .leading_icon(header_icon(HugeIcon::Add))
                .primary(true)
                .on_click(move |_, window, cx| {
                    new_app.update(cx, |surface, surface_cx| {
                        surface.create_study_editor_project(
                            StudyProjectTemplate::StatelessOverlay,
                            window,
                            surface_cx,
                        );
                    });
                }),
        )
        .separator()
        .child(menu_section_heading("RECENTLY USED", theme));

        for (idx, project) in editor.library.iter().enumerate() {
            let id = project.manifest.identifier.clone();
            let display_name = project.manifest.name.clone();
            let selected = editor.selected_id.as_deref() == Some(id.as_str());
            let select_app = app.clone();
            let click_id = id;
            menu = menu.child(
                MenuRow::compact(("study_editor_script_item", idx), display_name, theme)
                    .checked(selected)
                    .highlighted(selected)
                    .on_click(move |_, window, cx| {
                        select_app.update(cx, |surface, surface_cx| {
                            surface.select_study_editor_project(
                                click_id.clone(),
                                window,
                                surface_cx,
                            );
                        });
                    }),
            );
        }
        if !editor.published_scripts.is_empty() || editor.published_task.is_some() {
            menu = self.with_published(menu);
        }
        self.with_project_actions(menu)
    }

    fn with_published(self, mut menu: MenuPanel) -> MenuPanel {
        let editor = self.editor;
        let theme = self.theme;
        let selected_cloud_id = editor
            .selected_id
            .as_deref()
            .and_then(|id| editor.library.get(id))
            .and_then(|p| p.manifest.cloud.as_ref())
            .map(|c| c.cloud_id.as_str());
        menu = menu
            .separator()
            .child(menu_section_heading("PUBLISHED", theme));
        if editor.published_scripts.is_empty() {
            menu = menu.child(
                MenuRow::compact(
                    "se_menu_published_loading",
                    "Loading published scripts...",
                    theme,
                )
                .disabled(true),
            );
        } else {
            for (idx, summary) in editor.published_scripts.iter().enumerate() {
                let is_selected = selected_cloud_id == Some(summary.script_id.as_str());
                menu = menu.child(self.published_row(idx, summary, is_selected));
            }
        }
        menu
    }

    fn published_row(
        self,
        idx: usize,
        summary: &aeris_account_runtime::CloudScriptSummary,
        is_selected: bool,
    ) -> MenuRow {
        let Self { app, editor, theme } = self;
        let colors = theme.colors;
        let is_busy = editor.busy_label.is_some();
        let pub_app = app.clone();
        let del_pub_app = app.clone();
        let pub_summary = summary.clone();
        let del_summary = summary.clone();
        let ver_text = format!("v{}", summary.latest_version.max(1));
        let trailing = div()
            .flex_none()
            .flex()
            .items_center()
            .gap_1p5()
            .child(
                div()
                    .px_1p5()
                    .py_0p5()
                    .rounded(px(f32::from(
                        aeris_design_system::RadiusToken::Df.logical_pixels(),
                    )))
                    .bg(gpui_color(colors.active_bg))
                    .text_size(px(10.0))
                    .text_color(gpui_color(colors.text_secondary))
                    .child(ver_text),
            )
            .child(
                Button::new(("se_menu_published_del", idx), theme)
                    .variant(ButtonVariant::Ghost)
                    .button_size(ButtonSize::Sm)
                    .icon(header_icon(HugeIcon::Trash))
                    .aria_label(format!("Delete `{}` from Aeris Cloud", summary.name))
                    .danger_on_hover()
                    .disabled(is_busy)
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        del_pub_app.update(cx, |surface, surface_cx| {
                            surface.delete_published_study_permanently(
                                &del_summary,
                                window,
                                surface_cx,
                            );
                        });
                    }),
            );
        MenuRow::compact(("se_menu_published_item", idx), summary.name.clone(), theme)
            .checked(is_selected)
            .highlighted(is_selected)
            .disabled(is_busy)
            .trailing(trailing)
            .on_click(move |_, window, cx| {
                pub_app.update(cx, |surface, surface_cx| {
                    surface.open_published_study_in_editor(&pub_summary, window, surface_cx);
                });
            })
    }

    fn with_project_actions(self, menu: MenuPanel) -> MenuPanel {
        let Self { app, editor, theme } = self;
        let has_selection = editor.selected_id.is_some();
        let is_busy = editor.busy_label.is_some();

        let save_app = app.clone();
        let dup_app = app.clone();
        let rev_app = app.clone();
        let menu = menu
            .separator()
            .child(
                MenuRow::compact("se_menu_save", "Save & compile", theme)
                    .leading_icon(header_icon(HugeIcon::CheckIcon))
                    .disabled(!has_selection || is_busy)
                    .on_click(move |_, _, cx| {
                        save_app.update(cx, TerminalApp::validate_and_save_study_editor_project);
                    }),
            )
            .child(
                MenuRow::compact("se_menu_dup", "Make a copy...", theme)
                    .leading_icon(header_icon(HugeIcon::Copy))
                    .disabled(!has_selection)
                    .on_click(move |_, window, cx| {
                        dup_app.update(cx, |surface, surface_cx| {
                            surface.duplicate_study_editor_project(window, surface_cx);
                        });
                    }),
            )
            .child(
                MenuRow::compact("se_menu_revert", tr!(panels::STUDY_EDITOR_REVERT), theme)
                    .leading_icon(header_icon(HugeIcon::Refresh))
                    .disabled(!has_selection)
                    .on_click(move |_, window, cx| {
                        rev_app.update(cx, |surface, surface_cx| {
                            surface.revert_study_editor_project(window, surface_cx);
                        });
                    }),
            );
        self.with_bundle_actions(menu)
    }
    fn with_bundle_actions(self, menu: MenuPanel) -> MenuPanel {
        let Self { app, editor, theme } = self;
        let has_selection = editor.selected_id.is_some();
        let copy_app = app.clone();
        let import_app = app.clone();
        let del_app = app.clone();
        menu.child(
            MenuRow::compact("se_menu_copy_bundle", "Copy bundle to clipboard", theme)
                .leading_icon(header_icon(HugeIcon::Copy))
                .disabled(!has_selection)
                .on_click(move |_, _, cx| {
                    copy_app.update(cx, TerminalApp::export_study_editor_bundle);
                }),
        )
        .child(
            MenuRow::compact("se_menu_import", "Import bundle from clipboard", theme)
                .leading_icon(header_icon(HugeIcon::Download))
                .on_click(move |_, window, cx| {
                    import_app.update(cx, |surface, surface_cx| {
                        surface.import_study_editor_bundle(window, surface_cx);
                    });
                }),
        )
        .separator()
        .child(
            MenuRow::compact("se_menu_delete", tr!(panels::REMOVE), theme)
                .leading_icon(header_icon(HugeIcon::Trash))
                .destructive(true)
                .disabled(!has_selection)
                .on_click(move |_, window, cx| {
                    del_app.update(cx, |surface, surface_cx| {
                        surface.delete_study_editor_project(window, surface_cx);
                    });
                }),
        )
    }
    fn more_menu(self) -> MenuPanel {
        let Self { app, editor, theme } = self;
        let has_selection = editor.selected_id.is_some();
        let is_busy = editor.busy_label.is_some();
        let preview_app = app.clone();
        let fmt_app = app.clone();
        let dock_app = app.clone();
        let menu = MenuPanel::new(
            "study_editor_more_popover",
            MenuPlacement::Anchored {
                side: MenuSide::Below,
                align: MenuAlign::End,
            },
            theme,
        )
        .width(px(264.0))
        .when(editor.dock != StudyEditorDock::Bottom, |menu| {
            menu.child(
                MenuRow::compact(
                    "se_more_dock_bottom",
                    tr!(panels::STUDY_EDITOR_BOTTOM),
                    theme,
                )
                .leading_icon(header_icon(HugeIcon::SplitStacked))
                .on_click(move |_, _, cx| {
                    dock_app.update(cx, |app, cx| {
                        app.place_study_editor(StudyEditorDock::Bottom, cx);
                    });
                }),
            )
        })
        .child(menu_section_heading("TOOLS", theme))
        .child(
            MenuRow::compact("se_more_preview", "Preview / Test script", theme)
                .leading_icon(header_icon(HugeIcon::Play))
                .disabled(!has_selection || is_busy)
                .on_click(move |_, _, cx| {
                    preview_app.update(cx, |surface, surface_cx| {
                        surface.toggle_study_editor_popover(StudyEditorPopover::None, surface_cx);
                        surface.run_study_editor_preview_test(surface_cx);
                    });
                }),
        )
        .child(
            MenuRow::compact("se_more_format", "Format code", theme)
                .leading_icon(header_icon(HugeIcon::CodeSquare))
                .disabled(!has_selection || is_busy)
                .on_click(move |_, window, cx| {
                    fmt_app.update(cx, |surface, surface_cx| {
                        surface.toggle_study_editor_popover(StudyEditorPopover::None, surface_cx);
                        surface.format_study_editor_source(window, surface_cx);
                    });
                }),
        );
        let menu = self.with_navigation(menu);
        let menu = self.with_snapshot_actions(menu);
        let menu = self.with_editor_settings(menu);
        self.with_dev_pack(menu)
    }
    fn with_navigation(self, menu: MenuPanel) -> MenuPanel {
        let Self { app, editor, theme } = self;
        let find_app = app.clone();
        let snip_app = app.clone();
        menu.child(
            MenuRow::compact(
                "se_more_find",
                if editor.view_flags.has(EditorViewFlags::FIND) {
                    "Hide Find bar"
                } else {
                    "Find in code"
                },
                theme,
            )
            .leading_icon(header_icon(HugeIcon::Search))
            .on_click(move |_, _, cx| {
                find_app.update(cx, TerminalApp::toggle_study_editor_find);
            }),
        )
        .child(
            MenuRow::compact(
                "se_more_snippets",
                if editor.view_flags.has(EditorViewFlags::SNIPPETS) {
                    "Hide API & Snippets"
                } else {
                    "Show API & Snippets"
                },
                theme,
            )
            .leading_icon(header_icon(HugeIcon::Add))
            .on_click(move |_, _, cx| {
                snip_app.update(cx, TerminalApp::toggle_study_editor_snippets);
            }),
        )
    }

    fn with_snapshot_actions(self, menu: MenuPanel) -> MenuPanel {
        let Self { app, editor, theme } = self;
        let snapshot_app = app.clone();
        let rest_app = app.clone();
        let cons_app = app.clone();
        menu.child(
            MenuRow::compact("se_more_snap_save", "Save version snapshot", theme)
                .leading_icon(header_icon(HugeIcon::CheckIcon))
                .on_click(move |_, _, cx| {
                    snapshot_app.update(cx, |surface, surface_cx| {
                        surface.toggle_study_editor_popover(StudyEditorPopover::None, surface_cx);
                        surface.save_study_editor_snapshot(surface_cx);
                    });
                }),
        )
        .child(
            MenuRow::compact("se_more_snap_restore", "Restore latest snapshot", theme)
                .leading_icon(header_icon(HugeIcon::Refresh))
                .on_click(move |_, window, cx| {
                    rest_app.update(cx, |surface, surface_cx| {
                        surface.toggle_study_editor_popover(StudyEditorPopover::None, surface_cx);
                        surface.restore_study_editor_snapshot(window, surface_cx);
                    });
                }),
        )
        .child(
            MenuRow::compact(
                "se_more_console",
                if editor.drawer.is_open() {
                    "Hide Diagnostics console"
                } else {
                    "Show Diagnostics console"
                },
                theme,
            )
            .leading_icon(header_icon(HugeIcon::Info))
            .on_click(move |_, _, cx| {
                cons_app.update(cx, TerminalApp::toggle_study_editor_console);
            }),
        )
    }

    fn font_sizes(self) -> Div {
        let Self { app, editor, theme } = self;
        let mut font_sizes = div().flex().items_center().gap_1();
        for (px_label, size) in [(12usize, 12.0_f32), (13, 13.0), (14, 14.0)] {
            let active = (editor.font_size - size).abs() < 0.5;
            let f_app = app.clone();
            font_sizes = font_sizes.child(
                Button::new(("se_font_sz", px_label), theme)
                    .variant(ButtonVariant::Ghost)
                    .selected(active)
                    .button_size(ButtonSize::Sm)
                    .label(format!("{px_label}px"))
                    .on_click(move |_, _, cx| {
                        f_app.update(cx, |surface, surface_cx| {
                            surface.set_study_editor_font_size(size, surface_cx);
                        });
                    }),
            );
        }
        font_sizes
    }

    fn with_editor_settings(self, menu: MenuPanel) -> MenuPanel {
        let Self { app, editor, theme } = self;
        let colors = theme.colors;
        let ln_app = app.clone();
        let wrap_app = app.clone();
        let mini_app = app.clone();
        menu.separator()
            .child(menu_section_heading("EDITOR SETTINGS", theme))
            .child(
                MenuRow::compact("se_more_ln", "Line numbers", theme)
                    .checked(editor.view_flags.has(EditorViewFlags::LINE_NUMBERS))
                    .on_click(move |_, _, cx| {
                        ln_app.update(cx, TerminalApp::toggle_study_editor_line_numbers);
                    }),
            )
            .child(
                MenuRow::compact("se_more_wrap", "Word wrap", theme)
                    .checked(editor.view_flags.has(EditorViewFlags::WORD_WRAP))
                    .on_click(move |_, window, cx| {
                        wrap_app.update(cx, |surface, surface_cx| {
                            surface.toggle_study_editor_word_wrap(window, surface_cx);
                        });
                    }),
            )
            .child(
                MenuRow::compact("se_more_minimap", "Minimap", theme)
                    .checked(editor.view_flags.has(EditorViewFlags::MINIMAP))
                    .on_click(move |_, _, cx| {
                        mini_app.update(cx, TerminalApp::toggle_study_editor_minimap);
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_2()
                    .py_1()
                    .text_xs()
                    .text_color(gpui_color(colors.text_secondary))
                    .child("Font size")
                    .child(self.font_sizes()),
            )
    }

    fn with_dev_pack(self, menu: MenuPanel) -> MenuPanel {
        let Self { app, editor, theme } = self;
        let is_busy = editor.busy_label.is_some();
        let recheck_app = app.clone();
        let mut menu = menu
            .separator()
            .child(menu_section_heading("DEV PACK", theme));

        if matches!(
            editor.dev_pack_status,
            Some(StudyDevPackStatus::Unavailable)
        ) {
            let install_app = app.clone();
            menu = menu.child(
                MenuRow::compact(
                    "se_more_install_rust",
                    "Install Rust Dev Pack (~20s)",
                    theme,
                )
                .leading_icon(header_icon(HugeIcon::Download))
                .disabled(is_busy)
                .on_click(move |_, _, cx| {
                    install_app.update(cx, TerminalApp::install_study_editor_rust_dev_pack);
                }),
            );
        } else if matches!(
            editor.dev_pack_status,
            Some(StudyDevPackStatus::MissingSandboxTarget { .. })
        ) {
            let install_app = app.clone();
            menu = menu.child(
                MenuRow::compact("se_more_install_target", "Install wasm32 target", theme)
                    .leading_icon(header_icon(HugeIcon::Download))
                    .disabled(is_busy)
                    .on_click(move |_, _, cx| {
                        install_app.update(cx, TerminalApp::install_study_editor_dev_pack_target);
                    }),
            );
        }

        menu.child(
            MenuRow::compact("se_more_recheck", "Re-check Rust toolchain", theme)
                .leading_icon(header_icon(HugeIcon::Refresh))
                .disabled(is_busy)
                .on_click(move |_, _, cx| {
                    recheck_app.update(cx, TerminalApp::clean_study_editor_cache);
                }),
        )
    }
}

fn dev_pack_setup_banner(
    app: &Entity<TerminalApp>,
    editor: &StudyEditorDialogState,
    theme: &AerisTheme,
) -> Option<AnyElement> {
    let colors = theme.colors;
    let is_busy = editor.busy_label.is_some();
    let (message, action_label, is_full_install) = match &editor.dev_pack_status {
        Some(StudyDevPackStatus::Unavailable) => (
            "Install the minimal Rust + WASM Dev Pack (~20s, runs locally, no restart needed) to compile custom indicators.",
            "Install Rust Dev Pack",
            true,
        ),
        Some(StudyDevPackStatus::MissingSandboxTarget { .. }) => (
            "Rust is installed. Add the `wasm32-unknown-unknown` sandbox target to compile indicators locally.",
            "Install WASM target",
            false,
        ),
        _ => return None,
    };
    let install_app = app.clone();
    Some(
        div()
            .px_3()
            .py_2()
            .flex_none()
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .bg(gpui_color(colors.warning_subtle))
            .border_b(platform_border_width(theme))
            .border_color(gpui_color(colors.border_primary))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_xs()
                    .text_color(gpui_color(colors.text_primary))
                    .child(message),
            )
            .child(
                Button::new("study_editor_setup_dev_pack_btn", theme)
                    .variant(ButtonVariant::Ghost)
                    .button_size(ButtonSize::Sm)
                    .icon(header_icon(HugeIcon::Download))
                    .label(action_label)
                    .disabled(is_busy)
                    .on_click(move |_, _, cx| {
                        if is_full_install {
                            install_app.update(cx, TerminalApp::install_study_editor_rust_dev_pack);
                        } else {
                            install_app
                                .update(cx, TerminalApp::install_study_editor_dev_pack_target);
                        }
                    }),
            )
            .into_any_element(),
    )
}

fn publish_heading(
    app: &Entity<TerminalApp>,
    publish: &StudyPublishDialogState,
    theme: &AerisTheme,
) -> gpui::Div {
    let colors = theme.colors;
    let close_app = app.clone();
    let is_update = publish.existing_cloud_id.is_some();
    let title = if is_update {
        format!("Publish Update (v{})", publish.next_version)
    } else {
        "Publish to Aeris Cloud (v1)".to_string()
    };
    div()
        .flex()
        .items_center()
        .justify_between()
        .child(
            div()
                .text_sm()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(gpui_color(colors.text_primary))
                .child(title),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .text_xs()
                        .text_color(gpui_color(colors.text_tertiary))
                        .child(format!("Publisher: {}", publish.publisher_name)),
                )
                .child(
                    Button::new("study_publish_close", theme)
                        .variant(ButtonVariant::Ghost)
                        .on_secondary_surface()
                        .danger_on_hover()
                        .button_size(ButtonSize::Sm)
                        .icon(header_icon(HugeIcon::Close))
                        .aria_label("Close publish dialog")
                        .on_click(move |_, _, cx| {
                            close_app.update(cx, TerminalApp::close_study_editor_publish_dialog);
                        }),
                ),
        )
}
fn publish_visibility(
    app: &Entity<TerminalApp>,
    publish: &StudyPublishDialogState,
    theme: &AerisTheme,
) -> gpui::Div {
    let colors = theme.colors;
    let pub_vis_app = app.clone();
    let priv_vis_app = app.clone();
    let is_public = publish.visibility == aeris_study_sdk::CloudStudyVisibility::Public;
    let is_publishing = publish.status.is_publishing();
    div()
        .flex()
        .items_center()
        .gap_2()
        .child(
            div()
                .text_xs()
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(gpui_color(colors.text_secondary))
                .child("Visibility:"),
        )
        .child(
            Button::new("study_publish_vis_public", theme)
                .variant(ButtonVariant::Ghost)
                .selected(is_public)
                .button_size(ButtonSize::Sm)
                .label("Public (Community)")
                .disabled(is_publishing)
                .on_click(move |_, _, cx| {
                    pub_vis_app.update(cx, |surface, surface_cx| {
                        surface.set_study_publish_visibility(
                            aeris_study_sdk::CloudStudyVisibility::Public,
                            surface_cx,
                        );
                    });
                }),
        )
        .child(
            Button::new("study_publish_vis_private", theme)
                .variant(ButtonVariant::Ghost)
                .selected(!is_public)
                .button_size(ButtonSize::Sm)
                .label("Private (My Account)")
                .disabled(is_publishing)
                .on_click(move |_, _, cx| {
                    priv_vis_app.update(cx, |surface, surface_cx| {
                        surface.set_study_publish_visibility(
                            aeris_study_sdk::CloudStudyVisibility::Private,
                            surface_cx,
                        );
                    });
                }),
        )
}
fn source_disclosure(theme: &AerisTheme) -> gpui::Div {
    let colors = theme.colors;
    div()
        .px_2p5()
        .py_2()
        .rounded(px(f32::from(aeris_design_system::RadiusToken::Df.logical_pixels())))
        .bg(gpui_color(colors.warning_subtle))
        .border_1()
        .border_color(gpui_color(colors.warning))
        .flex()
        .flex_col()
        .gap_0p5()
        .child(
            div()
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(gpui_color(colors.text_warning))
                .child("Open-Source Notice"),
        )
        .child(
            div()
                .text_xs()
                .text_color(gpui_color(colors.text_secondary))
                .child(
                    "Aeris servers only store raw .rs source and never run scripts. Anyone with access compiles this script locally on their machine and can inspect the full source code.",
                ),
        )
}
fn publish_inputs(
    panel: gpui::Div,
    publish: &StudyPublishDialogState,
    theme: &AerisTheme,
) -> gpui::Div {
    panel
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .h(px(30.0))
                        .child(Input::new(&publish.name_input).platform(theme).flex_1()),
                )
                .child(
                    div().w(px(140.0)).h(px(30.0)).child(
                        Input::new(&publish.short_title_input)
                            .platform(theme)
                            .flex_1(),
                    ),
                ),
        )
        .child(
            div().h(px(30.0)).child(
                Input::new(&publish.description_input)
                    .platform(theme)
                    .flex_1(),
            ),
        )
        .child(
            div().h(px(30.0)).child(
                Input::new(&publish.changelog_input)
                    .platform(theme)
                    .flex_1(),
            ),
        )
}
fn publish_dialog_strip(
    app: &Entity<TerminalApp>,
    publish: &StudyPublishDialogState,
    theme: &AerisTheme,
) -> AnyElement {
    let colors = theme.colors;
    let submit_app = app.clone();
    let is_update = publish.existing_cloud_id.is_some();
    let is_publishing = publish.status.is_publishing();
    let submit_label = if is_publishing {
        format!("Publishing v{}…", publish.next_version)
    } else if is_update {
        format!("Publish v{}", publish.next_version)
    } else {
        "Publish v1".to_string()
    };
    div()
        .px_4()
        .py_3()
        .flex_none()
        .flex()
        .flex_col()
        .gap_2p5()
        .bg(gpui_color(colors.surface_secondary))
        .border_b(platform_border_width(theme))
        .border_color(gpui_color(colors.border_primary))
        .child(publish_heading(app, publish, theme))
        .child(source_disclosure(theme))
        .child(publish_visibility(app, publish, theme))
        .map(|panel| publish_inputs(panel, publish, theme))
        .when_some(publish.status.error(), |el, err| {
            el.child(
                div()
                    .text_xs()
                    .text_color(gpui_color(colors.danger))
                    .child(err.to_string()),
            )
        })
        .when(!publish.signed_in, |el| {
            el.child(
                div()
                    .text_xs()
                    .text_color(gpui_color(colors.warning))
                    .child("Sign in to your Aeris account to publish scripts to the cloud."),
            )
        })
        .child(
            div().flex().items_center().justify_end().gap_2().child(
                Button::new("study_publish_submit", theme)
                    .variant(ButtonVariant::PrimaryHollow)
                    .button_size(ButtonSize::Default)
                    .icon(header_icon(HugeIcon::ArrowUp))
                    .label(submit_label)
                    .disabled(!publish.signed_in || is_publishing)
                    .on_click(move |_, _, cx| {
                        submit_app.update(cx, TerminalApp::submit_study_editor_publish);
                    }),
            ),
        )
        .into_any_element()
}

fn find_strip(
    app: &Entity<TerminalApp>,
    editor: &StudyEditorDialogState,
    theme: &AerisTheme,
) -> AnyElement {
    let colors = theme.colors;
    let find_app = app.clone();
    let close_app = app.clone();
    div()
        .h(px(40.0))
        .px_4()
        .flex_none()
        .flex()
        .items_center()
        .gap_2()
        .bg(gpui_color(colors.surface_primary))
        .border_b(platform_border_width(theme))
        .border_color(gpui_color(colors.border_primary))
        .child(
            div()
                .flex_1()
                .h(px(28.0))
                .child(Input::new(&editor.search_input).platform(theme).flex_1()),
        )
        .child(
            Button::new("study_editor_find_next", theme)
                .variant(ButtonVariant::Ghost)
                .button_size(ButtonSize::Sm)
                .label("Next")
                .on_click(move |_, window, cx| {
                    find_app.update(cx, |surface, surface_cx| {
                        surface.find_in_study_editor(window, surface_cx);
                    });
                }),
        )
        .child(close_button(
            "study_editor_find_close",
            theme,
            move |_, cx| {
                close_app.update(cx, TerminalApp::close_study_editor_find);
            },
        ))
        .into_any_element()
}

fn snippet_buttons(app: &Entity<TerminalApp>, theme: &AerisTheme) -> gpui::Div {
    let mut row = div().flex().flex_wrap().items_center().gap_1p5();
    for (idx, snippet) in STUDY_SNIPPETS.iter().enumerate() {
        let insert_app = app.clone();
        let body = snippet.body;
        let doc = snippet.doc;
        row = row.child(
            Button::new(("study_editor_snip", idx), theme)
                .variant(ButtonVariant::Ghost)
                .button_size(ButtonSize::Sm)
                .label(snippet.label)
                .on_click(move |_, window, cx| {
                    insert_app.update(cx, |surface, surface_cx| {
                        surface.insert_study_editor_snippet(body, doc, window, surface_cx);
                    });
                }),
        );
    }
    row
}
fn completion_buttons(app: &Entity<TerminalApp>, theme: &AerisTheme) -> gpui::Div {
    let mut api_row = div().flex().flex_wrap().items_center().gap_1p5();
    for (idx, item) in matching_completions("", 10).into_iter().enumerate() {
        let insert_app = app.clone();
        let insert_text = item.insert;
        let doc_text = item.signature;
        api_row = api_row.child(
            Button::new(("study_editor_api", idx), theme)
                .variant(ButtonVariant::Ghost)
                .on_secondary_surface()
                .button_size(ButtonSize::Sm)
                .label(item.trigger)
                .on_click(move |_, window, cx| {
                    insert_app.update(cx, |surface, surface_cx| {
                        surface.insert_study_editor_snippet(
                            insert_text,
                            doc_text,
                            window,
                            surface_cx,
                        );
                    });
                }),
        );
    }
    api_row
}
fn snippets_strip(app: &Entity<TerminalApp>, theme: &AerisTheme) -> AnyElement {
    let colors = theme.colors;
    let close_app = app.clone();
    let row = snippet_buttons(app, theme);
    let api_row = completion_buttons(app, theme);
    div()
        .flex_none()
        .flex()
        .flex_col()
        .bg(gpui_color(colors.surface_secondary))
        .border_b(platform_border_width(theme))
        .border_color(gpui_color(colors.border_primary))
        .child(
            div()
                .h(px(30.0))
                .px_4()
                .flex()
                .items_center()
                .justify_between()
                .border_b(platform_border_width(theme))
                .border_color(gpui_color(colors.border_primary))
                .child(
                    div()
                        .text_xs()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(gpui_color(colors.text_secondary))
                        .child("API & Snippets"),
                )
                .child(close_button(
                    "study_editor_snippets_close",
                    theme,
                    move |_, cx| {
                        close_app.update(cx, TerminalApp::close_study_editor_snippets);
                    },
                )),
        )
        .child(
            div()
                .px_4()
                .py_2()
                .flex()
                .flex_col()
                .gap_1p5()
                .child(row)
                .child(api_row)
                .child(
                    div()
                        .text_xs()
                        .truncate()
                        .text_color(gpui_color(colors.text_tertiary))
                        .child(STUDY_API_QUICK_REF),
                ),
        )
        .into_any_element()
}

fn strategy_diagnostics(
    mut list: gpui::Stateful<gpui::Div>,
    telemetry: &WasmStudyTelemetry,
    theme: &AerisTheme,
) -> gpui::Stateful<gpui::Div> {
    let colors = theme.colors;
    if let Some(report) = &telemetry.strategy_report {
        let pnl_color = if report.net_profit >= 0.0 {
            gpui_color(colors.positive)
        } else {
            gpui_color(colors.danger)
        };
        let pf_text = if report.profit_factor.is_infinite() {
            "∞".to_string()
        } else {
            format!("{:.2}", report.profit_factor)
        };
        list = list.child(
                div()
                    .px_1()
                    .text_xs()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(pnl_color)
                    .child(format!(
                        "Strategy Tester: Net {:+.2} ({:+.2}%) · {} trades · Win {:.1}% · PF {pf_text} · Max DD {:.2}% · Sharpe {:.2} · B&H {:+.2}%",
                        report.net_profit,
                        report.net_profit_pct,
                        report.total_trades,
                        report.win_rate_pct,
                        report.max_drawdown_pct,
                        report.sharpe_ratio,
                        report.buy_and_hold_return_pct,
                    )),
            );
        for trade in report.trades.iter().rev().take(6) {
            let side = match trade.direction {
                aeris_study_sdk::strategy::StrategyDirection::Long => "LONG",
                aeris_study_sdk::strategy::StrategyDirection::Short => "SHORT",
            };
            let t_color = if trade.net_pnl >= 0.0 {
                gpui_color(colors.positive)
            } else {
                gpui_color(colors.danger)
            };
            list = list.child(div().px_1().text_xs().text_color(t_color).child(format!(
                "  #{}-{} {side} {} → {} | {:.2} → {:.2} | Net {:+.2}",
                trade.entry_bar,
                trade.exit_bar,
                trade.entry_id,
                trade.exit_id,
                trade.entry_price,
                trade.exit_price,
                trade.net_pnl,
            )));
        }
    }
    list
}
fn append_telemetry(
    mut list: gpui::Stateful<gpui::Div>,
    telemetry: &WasmStudyTelemetry,
    theme: &AerisTheme,
) -> gpui::Stateful<gpui::Div> {
    let colors = theme.colors;
    let elapsed_ms = Duration::from_micros(telemetry.elapsed_micros).as_secs_f64() * 1000.0;
    let fuel_pct = if telemetry.fuel_limit > 0 {
        let consumed = telemetry
            .fuel_consumed
            .to_f64()
            .expect("fuel fits the f64 range");
        let limit = telemetry
            .fuel_limit
            .to_f64()
            .expect("fuel fits the f64 range");
        (consumed / limit) * 100.0
    } else {
        0.0
    };
    let summary_line = format!(
        "Profile: {elapsed_ms:.2} ms · fuel {}/{} ({fuel_pct:.1}%) · {} bars · {} scene objs · {} alert(s)",
        telemetry.fuel_consumed,
        telemetry.fuel_limit,
        telemetry.bar_count,
        telemetry.scene_object_count,
        telemetry.alert_count,
    );
    list = list.child(
        div()
            .px_1()
            .text_xs()
            .text_color(gpui_color(colors.text_tertiary))
            .child(summary_line),
    );
    list = strategy_diagnostics(list, telemetry, theme);
    for entry in &telemetry.logs {
        let (tag, color) = match entry.level {
            WasmStudyLogLevel::Info => ("INFO", gpui_color(colors.text_secondary)),
            WasmStudyLogLevel::Warn => ("WARN", gpui_color(colors.text_warning)),
            WasmStudyLogLevel::Error => ("ERR", gpui_color(colors.text_danger)),
        };
        list = list.child(
            div()
                .px_1()
                .text_xs()
                .text_color(color)
                .child(format!("[{tag}] {}", entry.message)),
        );
    }
    list
}
fn console_actions(
    app: &Entity<TerminalApp>,
    theme: &AerisTheme,
    has_clearable: bool,
) -> gpui::Div {
    let close_app = app.clone();
    let copy_app = app.clone();
    let clear_app = app.clone();
    div()
        .flex()
        .items_center()
        .gap_1()
        .when(has_clearable, |el| {
            el.child(
                Button::new("study_editor_console_copy", theme)
                    .variant(ButtonVariant::Ghost)
                    .on_secondary_surface()
                    .button_size(ButtonSize::Sm)
                    .icon(header_icon(HugeIcon::Copy))
                    .label("Copy")
                    .tooltip(
                        TooltipSpec::new("Copy all console logs", theme)
                            .show_delay(TOOLTIP_OPEN_DELAY),
                    )
                    .on_click(move |_, _, cx| {
                        copy_app.update(cx, TerminalApp::copy_study_editor_console);
                    }),
            )
            .child(
                Button::new("study_editor_console_clear", theme)
                    .variant(ButtonVariant::Ghost)
                    .on_secondary_surface()
                    .button_size(ButtonSize::Sm)
                    .label("Clear")
                    .on_click(move |_, _, cx| {
                        clear_app.update(cx, TerminalApp::clear_study_editor_console);
                    }),
            )
        })
        .child(close_button(
            "study_editor_console_close",
            theme,
            move |_, cx| {
                close_app.update(cx, TerminalApp::close_study_editor_console);
            },
        ))
}
fn console_header(
    app: &Entity<TerminalApp>,
    editor: &StudyEditorDialogState,
    theme: &AerisTheme,
    has_clearable: bool,
) -> gpui::Div {
    let colors = theme.colors;
    div()
        .h(px(32.0))
        .px_4()
        .flex()
        .items_center()
        .justify_between()
        .border_b(platform_border_width(theme))
        .border_color(gpui_color(colors.border_primary))
        .child(
            div()
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(gpui_color(colors.text_secondary))
                .child(if editor.diagnostics.is_empty() {
                    "Console".to_string()
                } else {
                    format!("Console ({})", editor.diagnostics.len())
                }),
        )
        .child(console_actions(app, theme, has_clearable))
}
fn editor_telemetry(editor: &StudyEditorDialogState) -> Option<WasmStudyTelemetry> {
    editor
        .telemetry_sink
        .lock()
        .ok()
        .and_then(|g| g.clone())
        .or_else(|| editor.preview_telemetry.clone())
}
fn diagnostics_drawer(
    app: &Entity<TerminalApp>,
    editor: &StudyEditorDialogState,
    theme: &AerisTheme,
) -> AnyElement {
    let colors = theme.colors;
    let mut list = div()
        .id("study_editor_diag_list")
        .max_h(px(136.0))
        .overflow_y_scroll()
        .px_2()
        .py_1p5()
        .flex()
        .flex_col()
        .gap_0p5();

    if let Some(busy) = &editor.busy_label {
        list = list.child(
            div()
                .px_1()
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(gpui_color(colors.ring_primary))
                .child(busy.clone()),
        );
    } else if let Some(status) = &editor.status_message {
        list = list.child(
            div()
                .px_1()
                .text_xs()
                .text_color(gpui_color(colors.text_secondary))
                .child(status.clone()),
        );
    }
    let active_telemetry = editor_telemetry(editor);
    if let Some(telemetry) = &active_telemetry {
        list = append_telemetry(list, telemetry, theme);
    }
    for (idx, diag) in editor.diagnostics.iter().take(12).enumerate() {
        let code = diag.code.as_deref().unwrap_or("STUDY");
        let label = format!("{}:{} [{code}] {}", diag.line, diag.column, diag.message);
        let jump_app = app.clone();
        let line = diag.line;
        let column = diag.column;
        let is_error = diag.severity == StudyDiagnosticSeverity::Error;
        list = list.child(
            MenuRow::compact(("study_editor_diag", idx), label, theme)
                .destructive(is_error)
                .on_click(move |_, window, cx| {
                    jump_app.update(cx, |surface, surface_cx| {
                        surface.jump_to_study_editor_diagnostic(line, column, window, surface_cx);
                    });
                }),
        );
    }
    let has_clearable = !editor.diagnostics.is_empty()
        || editor.status_message.is_some()
        || active_telemetry.is_some();

    div()
        .flex_none()
        .flex()
        .flex_col()
        .bg(gpui_color(colors.surface_secondary))
        .border_t(platform_border_width(theme))
        .border_color(gpui_color(colors.border_primary))
        .child(console_header(app, editor, theme, has_clearable))
        .child(list)
        .into_any_element()
}

fn editor_status_tabs(
    app: &Entity<TerminalApp>,
    editor: &StudyEditorDialogState,
    theme: &AerisTheme,
    is_strategy_script: bool,
) -> gpui::Div {
    let toggle_console = app.clone();
    let toggle_strategy = app.clone();
    let diag_count = editor.diagnostics.len();
    let console_label = if let Some(busy) = &editor.busy_label {
        busy.clone()
    } else if diag_count > 0 {
        format!("Console ({diag_count})")
    } else {
        "Console".to_string()
    };
    let active_report = editor_telemetry(editor).and_then(|t| t.strategy_report);
    let show_strategy_tab = is_strategy_script || active_report.is_some();
    let strategy_label = if let Some(rep) = &active_report {
        format!("Strategy Tester ({:+.1}%)", rep.net_profit_pct)
    } else {
        "Strategy Tester".to_string()
    };
    div()
        .flex()
        .items_center()
        .gap_1()
        .child(
            Button::new("study_editor_status_btn", theme)
                .variant(ButtonVariant::Ghost)
                .button_size(ButtonSize::Sm)
                .label(console_label)
                .selected(editor.drawer.is_tab(StudyEditorBottomTab::Console))
                .tooltip(
                    TooltipSpec::new("Toggle Diagnostics console", theme)
                        .show_delay(TOOLTIP_OPEN_DELAY),
                )
                .on_click(move |_, _, cx| {
                    toggle_console.update(cx, TerminalApp::toggle_study_editor_console);
                }),
        )
        .when(show_strategy_tab, |row| {
            row.child(
                Button::new("study_editor_strategy_btn", theme)
                    .variant(ButtonVariant::Ghost)
                    .button_size(ButtonSize::Sm)
                    .label(strategy_label)
                    .selected(editor.drawer.is_tab(StudyEditorBottomTab::StrategyTester))
                    .tooltip(
                        TooltipSpec::new("Toggle Strategy Tester", theme)
                            .show_delay(TOOLTIP_OPEN_DELAY),
                    )
                    .on_click(move |_, _, cx| {
                        toggle_strategy
                            .update(cx, TerminalApp::toggle_study_editor_strategy_tester);
                    }),
            )
        })
}
fn editor_status_bar(
    app: &Entity<TerminalApp>,
    editor: &StudyEditorDialogState,
    width: f32,
    theme: &AerisTheme,
    cx: &App,
) -> AnyElement {
    let colors = theme.colors;
    let source_text = editor.source_input.read(cx).value();
    let script_version = super::study_editor_store::parse_script_version(&source_text);
    let spec = super::study_editor_store::parse_study_source_spec(&source_text, "");
    let is_strategy_script = spec.kind == aeris_study_sdk::project::StudyScriptKind::Strategy;
    let (line, col) = editor.source_input.read(cx).cursor_line_col();
    div()
        .h(px(28.0))
        .px_3()
        .flex_none()
        .flex()
        .items_center()
        .justify_between()
        .gap_3()
        .bg(gpui_color(colors.surface_primary))
        .child(editor_status_tabs(app, editor, theme, is_strategy_script))
        .child(
            div()
                .flex_none()
                .flex()
                .items_center()
                .gap_3()
                .text_xs()
                .text_color(gpui_color(colors.text_tertiary))
                .child(numeric_text(div()).child(format!("Line {line}, Col {col}")))
                .when(width >= 540.0, |row| {
                    row.child(format!("Aeris Script v{script_version}"))
                }),
        )
        .into_any_element()
}

fn editor_resize_handle(dock: StudyEditorDock, theme: &AerisTheme) -> AnyElement {
    let accent = gpui_color(theme.colors.primary);
    match dock {
        StudyEditorDock::Floating | StudyEditorDock::Right => div()
            .id("study_editor_width_handle")
            .debug_selector(|| "study_editor_width_handle".into())
            .group("study_editor_resize_x")
            .absolute()
            .occlude()
            .top_0()
            .bottom_0()
            .left_0()
            .w(px(16.0))
            .flex()
            .items_center()
            .justify_center()
            .cursor_col_resize()
            .on_drag(StudyEditorWidthDrag, |drag, _, _, cx| {
                cx.new(|_| drag.clone())
            })
            .child(
                div()
                    .w(px(3.0))
                    .h(px(64.0))
                    .rounded_full()
                    .bg(gpui_color(theme.colors.text_tertiary).opacity(0.55))
                    .group_hover("study_editor_resize_x", move |style| style.bg(accent)),
            )
            .into_any_element(),
        StudyEditorDock::Bottom => div()
            .id("study_editor_height_handle")
            .group("study_editor_resize_y")
            .absolute()
            .occlude()
            .top_0()
            .left_0()
            .right_0()
            .h(px(10.0))
            .flex()
            .items_center()
            .justify_center()
            .cursor_row_resize()
            .on_drag(StudyEditorHeightDrag, |drag, _, _, cx| {
                cx.new(|_| drag.clone())
            })
            .child(
                div()
                    .h(px(3.0))
                    .w(px(64.0))
                    .rounded_full()
                    .bg(gpui_color(theme.colors.text_tertiary).opacity(0.55))
                    .group_hover("study_editor_resize_y", move |style| style.bg(accent)),
            )
            .into_any_element(),
    }
}

fn code_minimap(source: &str, theme: &AerisTheme) -> AnyElement {
    let colors = theme.colors;
    let lines: Vec<&str> = source.lines().collect();
    let total = lines.len().max(1);
    let max_bars = 120usize;
    let step = total.div_ceil(max_bars);
    let mut column = div()
        .w(px(52.0))
        .h_full()
        .flex_none()
        .px_1p5()
        .py_2()
        .flex()
        .flex_col()
        .gap(px(1.0))
        .overflow_hidden()
        .bg(gpui_color(colors.surface_primary));

    for chunk in lines.chunks(step).take(max_bars) {
        let sample = chunk.first().copied().unwrap_or("");
        let trimmed = sample.trim();
        if trimmed.is_empty() {
            column = column.child(div().h(px(2.0)).w_full());
            continue;
        }
        let width_px =
            (f32::from(u8::try_from(trimmed.len().min(60)).unwrap_or(60)) / 60.0) * 38.0 + 4.0;
        let is_accent = trimmed.starts_with("//")
            || trimmed.starts_with("indicator!")
            || trimmed.starts_with("strategy!")
            || trimmed.starts_with("library!")
            || trimmed.starts_with("pub fn");
        let bar_color = if is_accent {
            gpui_color(colors.primary_subtle)
        } else {
            gpui_color(colors.border_primary)
        };
        column = column.child(
            div()
                .h(px(2.0))
                .w(px(width_px))
                .rounded(px(f32::from(
                    aeris_design_system::RadiusToken::Xs.logical_pixels(),
                )))
                .bg(bar_color),
        );
    }
    column.into_any_element()
}

fn completion_row(
    app: &Entity<TerminalApp>,
    editor: &StudyEditorDialogState,
    idx: usize,
    item: &StudyCompletion,
    theme: &AerisTheme,
) -> AnyElement {
    let colors = theme.colors;
    let popover = popover_colors(theme);
    let selected = idx == editor.autocomplete_selection;
    let click_app = app.clone();
    div()
        .id(("study_ac_item", idx))
        .px_2()
        .py_1()
        .rounded(px(f32::from(
            aeris_design_system::RadiusToken::Df.logical_pixels(),
        )))
        .when(selected, |el| el.bg(gpui_color(popover.active)))
        .when(!selected, |el| {
            el.hover(move |s| s.bg(gpui_color(popover.hover)))
        })
        .on_click(move |_, window, cx| {
            click_app.update(cx, |surface, surface_cx| {
                if let Some(ed) = surface.study_editor.as_mut() {
                    ed.accept_autocomplete(idx, window, surface_cx);
                    surface_cx.notify();
                }
            });
        })
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .text_xs()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(gpui_color(colors.text_primary))
                        .child(item.trigger),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(gpui_color(colors.text_tertiary))
                        .truncate()
                        .child(item.doc),
                ),
        )
        .into_any_element()
}
fn completion_popup(
    app: &Entity<TerminalApp>,
    editor: &StudyEditorDialogState,
    theme: &AerisTheme,
    cx: &App,
) -> Option<AnyElement> {
    (!editor.autocomplete_items.is_empty()).then(|| {
        let input_state = editor.source_input.read(cx);
        let input_bounds = input_state.input_bounds();
        let (caret_left, caret_top) =
            if let Some((caret_bounds, line_h)) = input_state.cursor_layout() {
                (
                    (caret_bounds.left() - input_bounds.left()).max(px(8.0)),
                    (caret_bounds.top() - input_bounds.top() + line_h + px(2.0)).max(px(16.0)),
                )
            } else {
                (px(16.0), px(28.0))
            };
        let mut list = popover_surface(
            div().id("study_editor_autocomplete_popup"),
            theme,
            px(f32::from(
                aeris_design_system::RadiusToken::Df.logical_pixels(),
            )),
        )
        .absolute()
        .left(caret_left)
        .top(caret_top)
        .w(px(340.0))
        .max_h(px(210.0))
        .overflow_y_scroll()
        .p_1()
        .flex()
        .flex_col()
        .gap_0p5();
        for (idx, item) in editor.autocomplete_items.iter().enumerate() {
            list = list.child(completion_row(app, editor, idx, item, theme));
        }
        list.into_any_element()
    })
}
fn documentation_popup(
    editor: &StudyEditorDialogState,
    theme: &AerisTheme,
    cx: &App,
) -> Option<AnyElement> {
    let colors = theme.colors;
    editor.hover_info.as_ref().map(|(pos, title, detail)| {
        let input_bounds = editor.source_input.read(cx).input_bounds();
        let left = (pos.x - input_bounds.left() + px(8.0)).max(px(8.0));
        let top = (pos.y - input_bounds.top() + px(18.0)).max(px(8.0));
        popover_surface(
            div().id("study_editor_hover_tooltip"),
            theme,
            px(f32::from(
                aeris_design_system::RadiusToken::Xl.logical_pixels(),
            )),
        )
        .absolute()
        .left(left)
        .top(top)
        .max_w(px(380.0))
        .px_2p5()
        .py_1p5()
        .flex()
        .flex_col()
        .gap_0p5()
        .child(
            div()
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(gpui_color(colors.text_primary))
                .child(title.clone()),
        )
        .when_some(detail.clone(), |el, doc| {
            el.child(
                div()
                    .text_xs()
                    .text_color(gpui_color(colors.text_secondary))
                    .child(doc),
            )
        })
        .into_any_element()
    })
}
fn handle_completion_key(
    surface: &mut TerminalApp,
    key: &str,
    window: &mut Window,
    surface_cx: &mut Context<TerminalApp>,
) -> bool {
    let Some(ed) = surface.study_editor.as_mut() else {
        return false;
    };
    if ed.autocomplete_items.is_empty() {
        return false;
    }
    match key {
        "down" => {
            let len = ed.autocomplete_items.len();
            ed.autocomplete_selection = (ed.autocomplete_selection + 1) % len;
            surface_cx.notify();
            true
        }
        "up" => {
            let len = ed.autocomplete_items.len();
            ed.autocomplete_selection = if ed.autocomplete_selection == 0 {
                len - 1
            } else {
                ed.autocomplete_selection - 1
            };
            surface_cx.notify();
            true
        }
        "tab" | "enter" => {
            let idx = ed.autocomplete_selection;
            ed.accept_autocomplete(idx, window, surface_cx);
            surface_cx.notify();
            true
        }
        "escape" => {
            ed.autocomplete_items.clear();
            surface_cx.notify();
            true
        }
        _ => false,
    }
}
fn code_editor_canvas(
    app: &Entity<TerminalApp>,
    editor: &StudyEditorDialogState,
    theme: &AerisTheme,
    cx: &App,
) -> AnyElement {
    let key_app = app.clone();
    let hover_app = app.clone();
    let hover_input = editor.source_input.clone();
    let diag_snapshot = editor
        .diagnostics_handle
        .lock()
        .map_or_default(|g| g.clone());
    div()
        .id("study_editor_code_wrapper")
        .relative()
        .flex_1()
        .w_full()
        .min_h_0()
        .flex()
        .flex_col()
        .capture_key_down(move |ev, window, cx| {
            let handled = key_app.update(cx, |surface, cx| {
                handle_completion_key(surface, ev.keystroke.key.as_str(), window, cx)
            });
            if handled {
                cx.stop_propagation();
            }
        })
        .on_mouse_move(move |ev, _, cx| {
            let offset_opt = hover_input.read(cx).byte_offset_for_position(ev.position);
            let next_hover = offset_opt.and_then(|offset| {
                let source = hover_input.read(cx).value();
                if let Some(diag) = diag_snapshot.iter().find(|d| {
                    let (s, e) = diagnostic_token_byte_range(&source, d.line, d.column);
                    offset >= s && offset <= e
                }) {
                    let title = diag
                        .code
                        .as_deref()
                        .map_or_else(|| "Diagnostic".to_string(), |c| format!("[{c}]"));
                    return Some((ev.position, title, Some(diag.message.clone())));
                }
                doc_at_byte_offset(&source, offset).map(|comp| {
                    (
                        ev.position,
                        comp.signature.to_string(),
                        Some(comp.doc.to_string()),
                    )
                })
            });
            hover_app.update(cx, |surface, surface_cx| {
                if let Some(ed) = surface.study_editor.as_mut()
                    && ed.hover_info != next_hover
                {
                    ed.hover_info = next_hover;
                    surface_cx.notify();
                }
            });
        })
        .child(
            TextArea::code_editor(&editor.source_input, theme)
                .syntax_highlighter(editor.highlighter_for(theme))
                .line_numbers(editor.view_flags.has(EditorViewFlags::LINE_NUMBERS))
                .font_size(px(editor.font_size)),
        )
        .children(completion_popup(app, editor, theme, cx))
        .children(documentation_popup(editor, theme, cx))
        .into_any_element()
}
fn empty_editor(app: &Entity<TerminalApp>, theme: &AerisTheme) -> AnyElement {
    let colors = theme.colors;
    let create_app = app.clone();
    div()
        .flex_1()
        .w_full()
        .min_h_0()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap_3()
        .bg(gpui_color(colors.surface_primary))
        .text_sm()
        .text_color(gpui_color(colors.text_secondary))
        .child(tr!(panels::STUDY_EDITOR_NO_PROJECTS))
        .child(
            Button::new("study_editor_empty_create", theme)
                .variant(ButtonVariant::Ghost)
                .button_size(ButtonSize::Sm)
                .icon(header_icon(HugeIcon::Add))
                .label("New study")
                .on_click(move |_, window, cx| {
                    create_app.update(cx, |surface, surface_cx| {
                        surface.create_study_editor_project(
                            StudyProjectTemplate::StatelessOverlay,
                            window,
                            surface_cx,
                        );
                    });
                }),
        )
        .into_any_element()
}
fn editor_workspace(
    app: &Entity<TerminalApp>,
    editor: &StudyEditorDialogState,
    theme: &AerisTheme,
    cx: &App,
) -> gpui::Div {
    let has_selection = editor.selected_id.is_some();
    let code_canvas = if has_selection {
        code_editor_canvas(app, editor, theme, cx)
    } else {
        empty_editor(app, theme)
    };
    let minimap_source = (has_selection && editor.view_flags.has(EditorViewFlags::MINIMAP))
        .then(|| editor.source_input.read(cx).value());
    div()
        .flex_1()
        .min_h_0()
        .min_w_0()
        .w_full()
        .flex()
        .flex_row()
        .overflow_hidden()
        .child(
            div()
                .flex_1()
                .min_h_0()
                .min_w_0()
                .flex()
                .flex_col()
                .overflow_hidden()
                .child(code_canvas),
        )
        .when_some(minimap_source, |row, src| {
            row.child(code_minimap(&src, theme))
        })
}
fn editor_panel_frame(
    editor: &StudyEditorDialogState,
    width: f32,
    theme: &AerisTheme,
) -> gpui::Stateful<Div> {
    let colors = theme.colors;
    let panel = div()
        .id("study_editor_panel")
        .debug_selector(|| "study_editor_panel".into())
        .relative()
        .flex_none()
        .flex()
        .flex_col()
        .overflow_hidden()
        .occlude()
        .bg(gpui_color(colors.surface_primary));
    if editor.maximized {
        panel.size_full()
    } else {
        match editor.dock {
            StudyEditorDock::Floating => panel
                .absolute()
                .top_0()
                .right_0()
                .h_full()
                .w(px(width))
                .pl(px(16.0))
                .shadow(vec![
                    gpui::BoxShadow::new(
                        px(-2.0),
                        px(0.0),
                        gpui_color(colors.border_primary).opacity(0.55),
                    )
                    .blur_radius(px(14.0)),
                ]),
            StudyEditorDock::Right => panel
                .border_l(platform_border_width(theme))
                .border_color(gpui_color(colors.border_primary))
                .w(px(width))
                .h_full()
                .pl(px(16.0)),
            StudyEditorDock::Bottom => panel
                .border_t(platform_border_width(theme))
                .border_color(gpui_color(colors.border_primary))
                .w_full()
                .h(px(editor.height))
                .max_h_full()
                .pt(px(6.0)),
        }
    }
}

pub(super) fn study_editor_panel(
    app: &Entity<TerminalApp>,
    editor: &StudyEditorDialogState,
    symbol_timeframe: &str,
    available: f32,
    theme: &AerisTheme,
    cx: &App,
) -> AnyElement {
    let drawer = editor.drawer;
    let width = if editor.maximized {
        available
    } else {
        editor.dock.panel_width(editor.width, available)
    };
    let panel = editor_panel_frame(editor, width, theme);
    let setup_banner = dev_pack_setup_banner(app, editor, theme);
    let publish_strip = editor
        .publish_dialog
        .as_ref()
        .map(|publish| publish_dialog_strip(app, publish, theme));
    panel
        .child(EditorUi { app, editor, theme }.title_bar())
        .child(editor_action_bar(app, editor, theme, width, cx))
        .children(setup_banner)
        .children(publish_strip)
        .when(editor.view_flags.has(EditorViewFlags::FIND), |el| {
            el.child(find_strip(app, editor, theme))
        })
        .when(editor.view_flags.has(EditorViewFlags::SNIPPETS), |el| {
            el.child(snippets_strip(app, theme))
        })
        .child(editor_workspace(app, editor, theme, cx))
        .when(drawer.is_open(), |el| {
            if drawer.is_tab(StudyEditorBottomTab::StrategyTester) {
                let report = editor_telemetry(editor).and_then(|t| t.strategy_report);
                el.child(strategy_tester_drawer(
                    app,
                    editor,
                    report.as_ref(),
                    symbol_timeframe,
                    theme,
                ))
            } else {
                el.child(diagnostics_drawer(app, editor, theme))
            }
        })
        .child(editor_status_bar(app, editor, width, theme, cx))
        .when(!editor.maximized, |panel| {
            panel.child(editor_resize_handle(editor.dock, theme))
        })
        .into_any_element()
}

impl TerminalApp {
    fn refresh_active_surface_user_scripts(&self, cx: &mut Context<Self>) {
        self.active_surface().update(cx, |ws, ws_cx| {
            ws.refresh_user_scripts_cache(ws_cx);
        });
    }

    fn study_editor_data_root(&self) -> std::path::PathBuf {
        self.saved
            .writer()
            .map(|writer| writer.data_root().to_path_buf())
            .or_else(|| {
                aeris_platform_runtime::active_data_root()
                    .ok()
                    .map(|root| root.path().to_path_buf())
            })
            .unwrap_or_default()
    }

    fn post_study_editor_notice(&mut self, notice: notification_center::UserNotice) {
        let stack = toaster::ToastStack::of(&self.active_surface());
        self.notices
            .toaster_mut()
            .post_notice(stack, notice, Instant::now());
    }

    pub(super) fn open_study_editor_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(editor) = self.study_editor.as_mut() {
            editor.view_flags.set(EditorViewFlags::HIDDEN, false);
        } else {
            let data_root = self.study_editor_data_root();
            let theme = self.theme;
            self.study_editor = Some(StudyEditorDialogState::open(&data_root, &theme, window, cx));
        }
        cx.notify();
    }

    pub(super) fn open_study_editor_for_project(
        &mut self,
        identifier: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let data_root = self.study_editor_data_root();
        if data_root.as_os_str().is_empty() {
            return;
        }
        let theme = self.theme;
        if let Some(dialog) = self.study_editor.as_mut() {
            dialog.view_flags.set(EditorViewFlags::HIDDEN, false);
            dialog.select_project(identifier.to_string(), window, cx);
        } else {
            self.study_editor = Some(StudyEditorDialogState::open_for_project(
                &data_root,
                Some(identifier),
                &theme,
                window,
                cx,
            ));
        }
        cx.notify();
    }

    pub(super) fn toggle_study_editor_panel(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.visible_study_editor().is_some() {
            self.hide_study_editor(window, cx);
        } else {
            self.open_study_editor_dialog(window, cx);
        }
    }

    pub(super) fn visible_study_editor(&self) -> Option<&StudyEditorDialogState> {
        self.study_editor
            .as_ref()
            .filter(|editor| !editor.view_flags.has(EditorViewFlags::HIDDEN))
    }

    fn hide_study_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(editor) = self.study_editor.as_mut() {
            editor.view_flags.set(EditorViewFlags::HIDDEN, true);
            editor.popover = StudyEditorPopover::None;
            editor.hover_info = None;
            self.window.chrome_focus().focus(window, cx);
            cx.notify();
        }
    }

    fn publication_notes_input(
        window: &mut Window,
        cx: &mut Context<Self>,
        version: Option<u32>,
    ) -> Entity<InputState> {
        let placeholder = version.map_or_else(
            || "Initial release notes (optional)".to_string(),
            |v| format!("Release notes for v{v}"),
        );
        cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
    }
    fn publish_form(
        &self,
        dialog: &StudyEditorDialogState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<StudyPublishDialogState> {
        // Account state comes from the desktop account owner; a validation root has none.
        let menu = self
            .lifecycle
            .account()
            .map_or_else(aeris_desktop::account::unavailable_menu_state, |account| {
                account.menu_state()
            });
        let signed_in = menu.online();
        let publisher_name = if menu.presentation.display_name.trim().is_empty() {
            "Aeris Trader".to_string()
        } else {
            menu.presentation.display_name.clone()
        };
        let project_id = dialog.selected_id.clone()?;
        let project = dialog.library.get(&project_id)?;
        let source = dialog.source_input.read(cx).value().to_string();
        let parsed =
            super::study_editor_store::parse_study_source_spec(&source, &project.manifest.name);
        let owned_cloud = project
            .manifest
            .cloud
            .as_ref()
            .filter(|cloud| signed_in && cloud.publisher_id == menu.presentation.account_id);
        let existing_cloud_id = owned_cloud.map(|c| c.cloud_id.clone());
        let next_version = owned_cloud.map_or(1, |c| c.installed_version.saturating_add(1));
        let initial_name = parsed
            .declared_title
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| project.manifest.name.clone());
        let initial_short = parsed
            .short_title
            .or_else(|| project.manifest.short_title.clone())
            .unwrap_or_default();
        let initial_desc = owned_cloud
            .and_then(|c| c.description.clone())
            .unwrap_or_default();
        let initial_vis = owned_cloud.map_or(aeris_study_sdk::CloudStudyVisibility::Public, |c| {
            c.visibility
        });
        let mut field = |label: &'static str, value: String| {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder(label));
            input.update(cx, |input, cx| input.set_value(value, window, cx));
            input
        };
        let name_input = field("Script name", initial_name);
        let short_title_input = field("Short title (optional)", initial_short);
        let description_input = field("Description (shown in Community catalog)", initial_desc);
        let changelog_input = Self::publication_notes_input(
            window,
            cx,
            existing_cloud_id.as_ref().map(|_| next_version),
        );
        Some(StudyPublishDialogState {
            project_id,
            existing_cloud_id,
            next_version,
            publisher_name,
            signed_in,
            name_input,
            short_title_input,
            description_input,
            changelog_input,
            visibility: initial_vis,
            status: StudyPublishStatus::Editing,
        })
    }
    pub(super) fn open_study_editor_publish_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(dialog) = self.study_editor.as_ref() else {
            return;
        };
        if dialog.publish_dialog.is_some() {
            if let Some(dialog) = self.study_editor.as_mut() {
                dialog.publish_dialog = None;
            }
            cx.notify();
            return;
        }
        let Some(form) = self.publish_form(dialog, window, cx) else {
            return;
        };
        if let Some(dialog) = self.study_editor.as_mut() {
            dialog.popover = StudyEditorPopover::None;
            dialog.publish_dialog = Some(form);
        }
        cx.notify();
    }

    pub(super) fn close_study_editor_publish_dialog(&mut self, cx: &mut Context<Self>) {
        if let Some(dialog) = self.study_editor.as_mut() {
            dialog.publish_dialog = None;
            cx.notify();
        }
    }

    pub(super) fn set_study_publish_visibility(
        &mut self,
        visibility: aeris_study_sdk::CloudStudyVisibility,
        cx: &mut Context<Self>,
    ) {
        if let Some(publish) = self
            .study_editor
            .as_mut()
            .and_then(|d| d.publish_dialog.as_mut())
        {
            publish.visibility = visibility;
            cx.notify();
        }
    }
}

struct StudyPublication {
    project_id: String,
    existing_cloud_id: Option<String>,
    expected_version: u32,
    name: String,
    short_title: Option<String>,
    description: String,
    changelog: String,
    visibility: aeris_study_sdk::CloudStudyVisibility,
    source: String,
    capabilities: Vec<String>,
}

struct PublishedStudy {
    summary: aeris_account_runtime::CloudScriptSummary,
    updated_project: aeris_study_sdk::project::StudyProject,
}

enum PublicationFailure {
    Header(usize),
    Build(usize),
}
impl StudyPublication {
    fn begin(dialog: &mut StudyEditorDialogState, cx: &mut Context<TerminalApp>) -> Option<Self> {
        let publish = dialog.publish_dialog.as_mut()?;
        if !publish.signed_in || publish.status.is_publishing() {
            return None;
        }
        let name = publish.name_input.read(cx).value().trim().to_string();
        if name.is_empty() {
            publish.status = StudyPublishStatus::Failed("Script name is required.".to_string());
            cx.notify();
            return None;
        }
        let short_raw = publish
            .short_title_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        let short_title = (!short_raw.is_empty()).then_some(short_raw);
        let description = publish
            .description_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        let changelog = publish.changelog_input.read(cx).value().trim().to_string();
        let visibility = publish.visibility;
        let project_id = publish.project_id.clone();
        let existing_cloud_id = publish.existing_cloud_id.clone();
        let expected_version = publish.next_version.saturating_sub(1);
        let source = dialog.source_input.read(cx).value().to_string();
        let capabilities = dialog.library.get(&project_id).map_or_else(
            || vec!["market_bars".to_string()],
            |p| super::study_editor_store::capabilities_as_wire_strings(&p.manifest.capabilities),
        );
        publish.status = StudyPublishStatus::Publishing;
        dialog.busy_label = Some(format!("Building & publishing `{name}`…"));
        cx.notify();
        Some(Self {
            project_id,
            existing_cloud_id,
            expected_version,
            name,
            short_title,
            description,
            changelog,
            visibility,
            source,
            capabilities,
        })
    }
    fn validate_build(
        &self,
        store: &StudyProjectStore,
    ) -> Result<(String, u32), PublicationFailure> {
        let source = &self.source;
        let name = &self.name;
        let (spec, header_diags) =
            super::study_editor_store::parse_study_source_spec_with_diagnostics(source, name);
        if !header_diags.is_empty() {
            return Err(PublicationFailure::Header(header_diags.len()));
        }
        let artifact = compile_study_source_to_wasm_superseding(source, Some(store))
            .map_err(|diags| PublicationFailure::Build(diags.len()))?;
        if let Err(error) = store.save_last_good_wasm(
            &self.project_id,
            &artifact.source_sha256,
            &artifact.toolchain_identity,
            &artifact.wasm_bytes,
        ) {
            diagnostic!("Could not cache the verified study build: {error}");
        }
        Ok((spec.kind.as_str().to_string(), spec.script_version))
    }
    fn publish(
        self,
        client: &aeris_account_runtime::CommunityScriptsClient,
        kind: String,
        script_version: u32,
    ) -> Result<
        aeris_account_runtime::CloudScriptSummary,
        aeris_account_runtime::CommunityScriptsError,
    > {
        let Self {
            existing_cloud_id,
            expected_version,
            name,
            short_title,
            description,
            changelog,
            visibility,
            source,
            capabilities,
            ..
        } = self;
        if let Some(cloud_id) = existing_cloud_id {
            client.publish_version(
                &cloud_id,
                &aeris_account_runtime::PublishVersionRequest {
                    expected_version,
                    name,
                    short_title,
                    description,
                    kind,
                    visibility: visibility.as_str().to_string(),
                    sdk_compatibility_epoch: aeris_study_sdk::STUDY_SDK_COMPATIBILITY_EPOCH,
                    script_version,
                    capabilities,
                    tags: Vec::new(),
                    changelog,
                    source,
                },
            )
        } else {
            client.publish_new(&aeris_account_runtime::PublishScriptRequest {
                name,
                short_title,
                description,
                kind,
                visibility: visibility.as_str().to_string(),
                sdk_compatibility_epoch: aeris_study_sdk::STUDY_SDK_COMPATIBILITY_EPOCH,
                script_version,
                capabilities,
                tags: Vec::new(),
                changelog,
                source,
            })
        }
    }
}

impl TerminalApp {
    fn published_study(&mut self, published: PublishedStudy, surface_cx: &mut Context<Self>) {
        let PublishedStudy {
            summary,
            updated_project,
        } = published;
        if let Some(dialog) = self.study_editor.as_mut() {
            dialog.busy_label = None;
            dialog.publish_dialog = None;
            dialog.status_message = Some(format!(
                "Published `{}` v{} ({}) as {}",
                summary.name, summary.latest_version, summary.visibility, summary.publisher_name
            ));
            if let Some(existing) = dialog
                .published_scripts
                .iter_mut()
                .find(|s| s.script_id == summary.script_id)
            {
                *existing = summary.clone();
            } else {
                dialog.published_scripts.insert(0, summary.clone());
            }
            drop(dialog.library.replace_loaded(updated_project));
        }
        self.refresh_active_surface_user_scripts(surface_cx);
        self.post_study_editor_notice(notification_center::UserNotice {
            key: notification_center::NoticeKey {
                scope: 0,
                kind: "study_publish",
            },
            severity: notification_center::NoticeSeverity::Info,
            tone: notification_center::NoticeTone::Positive,
            source: notification_center::NoticeSource::Workspace,
            title: "Script published",
            detail: format!(
                "{} v{} ({}) published by {}.",
                summary.name, summary.latest_version, summary.visibility, summary.publisher_name
            ),
            action: None,
            lifetime: notification_center::NoticeLifetime::Timed(Duration::from_secs(5)),
        });
    }
    pub(super) fn submit_study_editor_publish(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = self.study_editor.as_mut() else {
            return;
        };
        let Some(publication) = StudyPublication::begin(dialog, cx) else {
            return;
        };
        let project_id = publication.project_id.clone();
        let store = dialog.store.clone();
        let client = self.lifecycle.community_scripts().clone();
        cx.spawn(async move |app, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
let (kind, version) = publication.validate_build(&store).map_err(|error| match error {
PublicationFailure::Header(count) => format!("Fix {count} header diagnostic(s) before publishing."),
PublicationFailure::Build(count) => format!("Local build failed ({count} diagnostic(s)); fix errors before publishing."),
})?;
let summary = publication.publish(&client, kind, version).map_err(|error| error.to_string())?;
                    let updated_project = store.record_cloud_publish(&project_id, &summary)?;
Ok::<_,String>(PublishedStudy{summary,updated_project})
                })
                .await;

            drop(app.update(cx, |surface, surface_cx| {
                match result {
Ok(published)=>surface.published_study(published,surface_cx),
                    Err(err) => {
                        if let Some(dialog) = surface.study_editor.as_mut() {
                            dialog.busy_label = None;
                            if let Some(publish) = dialog.publish_dialog.as_mut() {
                                publish.status = StudyPublishStatus::Failed(err);
                            }
                        }
                    }
                }
                surface_cx.notify();
            }));
        })
        .detach();
    }

    pub(super) fn close_study_editor_dialog(&mut self, cx: &mut Context<Self>) {
        if self.study_editor.take().is_some() {
            cx.notify();
        }
    }

    fn place_study_editor(&mut self, dock: StudyEditorDock, cx: &mut Context<Self>) {
        if let Some(editor) = self.study_editor.as_mut() {
            editor.dock = dock;
            editor.maximized = false;
            editor.popover = StudyEditorPopover::None;
            cx.notify();
        }
    }

    fn toggle_study_editor_dock(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = self.visible_study_editor() {
            let target = match editor.dock {
                StudyEditorDock::Floating => StudyEditorDock::Right,
                StudyEditorDock::Right | StudyEditorDock::Bottom => StudyEditorDock::Floating,
            };
            self.place_study_editor(target, cx);
        }
    }

    fn toggle_study_editor_expanded(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = self.study_editor.as_mut() {
            editor.maximized = !editor.maximized;
            editor.popover = StudyEditorPopover::None;
            cx.notify();
        }
    }

    pub(super) fn toggle_study_editor_minimap(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = self.study_editor.as_mut() {
            editor.view_flags.toggle(EditorViewFlags::MINIMAP);
            cx.notify();
        }
    }

    pub(super) fn set_study_editor_width(
        &mut self,
        width: f32,
        available: f32,
        cx: &mut Context<Self>,
    ) {
        if let Some(editor) = self.study_editor.as_mut() {
            let clamped = editor.dock.panel_width(width, available);
            if (editor.width - clamped).abs() >= 1.0 {
                editor.width = clamped;
                cx.notify();
            }
        }
    }

    pub(super) fn set_study_editor_height(&mut self, height: f32, cx: &mut Context<Self>) {
        if let Some(editor) = self.study_editor.as_mut() {
            let clamped = height.clamp(220.0, 640.0);
            if (editor.height - clamped).abs() >= 1.0 {
                editor.height = clamped;
                cx.notify();
            }
        }
    }

    pub(super) fn toggle_study_editor_popover(
        &mut self,
        target: StudyEditorPopover,
        cx: &mut Context<Self>,
    ) {
        if let Some(editor) = self.study_editor.as_mut() {
            editor.popover = if editor.popover == target {
                StudyEditorPopover::None
            } else {
                target
            };
            cx.notify();
        }
    }

    pub(super) fn toggle_study_editor_find(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = self.study_editor.as_mut() {
            editor.view_flags.toggle(EditorViewFlags::FIND);
            editor.popover = StudyEditorPopover::None;
            cx.notify();
        }
    }

    pub(super) fn close_study_editor_find(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = self.study_editor.as_mut() {
            editor.view_flags.set(EditorViewFlags::FIND, false);
            cx.notify();
        }
    }

    pub(super) fn toggle_study_editor_snippets(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = self.study_editor.as_mut() {
            editor.view_flags.toggle(EditorViewFlags::SNIPPETS);
            editor.popover = StudyEditorPopover::None;
            cx.notify();
        }
    }

    pub(super) fn close_study_editor_snippets(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = self.study_editor.as_mut() {
            editor.view_flags.set(EditorViewFlags::SNIPPETS, false);
            cx.notify();
        }
    }

    pub(super) fn toggle_study_editor_console(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = self.study_editor.as_mut() {
            editor.drawer.toggle(StudyEditorBottomTab::Console);
            editor.popover = StudyEditorPopover::None;
            cx.notify();
        }
    }

    pub(super) fn toggle_study_editor_strategy_tester(&mut self, cx: &mut Context<Self>) {
        self.sync_strategy_tester_charts(false, cx);
        if let Some(editor) = self.study_editor.as_mut() {
            editor.drawer.toggle(StudyEditorBottomTab::StrategyTester);
            editor.popover = StudyEditorPopover::None;
            cx.notify();
        }
    }

    pub(super) fn set_strategy_tester_subtab(
        &mut self,
        subtab: StrategyTesterSubtab,
        cx: &mut Context<Self>,
    ) {
        if let Some(editor) = self.study_editor.as_mut() {
            editor.strategy_subtab = subtab;
            cx.notify();
        }
    }

    pub(super) fn sync_strategy_tester_charts(&mut self, auto_open: bool, cx: &mut Context<Self>) {
        let theme = self.theme;
        let (report, eq_chart, dd_chart, changed) = {
            let Some(editor) = self.study_editor.as_mut() else {
                return;
            };
            let report = editor
                .telemetry_sink
                .lock()
                .ok()
                .and_then(|g| g.clone())
                .or_else(|| editor.preview_telemetry.clone())
                .and_then(|t| t.strategy_report);
            let Some(report) = report else {
                return;
            };
            let key = StrategyReportKey::of(&report);
            let changed = editor.strategy_report_key != Some(key);
            if changed {
                editor.strategy_report_key = Some(key);
            }
            if auto_open && editor.diagnostics.is_empty() {
                editor.drawer = StudyEditorDrawer::Open(StudyEditorBottomTab::StrategyTester);
            }
            (
                report,
                editor.strategy_equity_chart.clone(),
                editor.strategy_drawdown_chart.clone(),
                changed,
            )
        };
        if changed {
            let (eq_spec, dd_spec) =
                super::strategy_tester_panel::build_equity_and_drawdown_specs(&report, &theme);
            eq_chart.update(cx, |chart, chart_cx| {
                chart.set_data(&eq_spec, &theme);
                chart_cx.notify();
            });
            dd_chart.update(cx, |chart, chart_cx| {
                chart.set_data(&dd_spec, &theme);
                chart_cx.notify();
            });
        }
    }

    pub(super) fn close_study_editor_console(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = self.study_editor.as_mut() {
            editor.drawer = StudyEditorDrawer::Closed;
            cx.notify();
        }
    }

    pub(super) fn clear_study_editor_console(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = self.study_editor.as_mut() {
            editor.diagnostics.clear();
            editor.sync_diagnostics_handle();
            editor.preview_telemetry = None;
            editor.status_message = None;
            if let Ok(mut guard) = editor.telemetry_sink.lock() {
                *guard = None;
            }
            cx.notify();
        }
    }

    pub(super) fn copy_study_editor_console(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.study_editor.as_mut() else {
            return;
        };
        let mut lines: Vec<String> = Vec::new();
        if let Some(busy) = &editor.busy_label {
            lines.push(busy.clone());
        } else if let Some(status) = &editor.status_message {
            lines.push(status.clone());
        }
        let active_telemetry = editor
            .telemetry_sink
            .lock()
            .ok()
            .and_then(|g| g.clone())
            .or_else(|| editor.preview_telemetry.clone());
        if let Some(telemetry) = &active_telemetry {
            let elapsed_ms = Duration::from_micros(telemetry.elapsed_micros).as_secs_f64() * 1000.0;
            lines.push(format!(
                "Profile: {elapsed_ms:.2} ms · fuel {}/{} · {} bars · {} scene objs · {} alert(s)",
                telemetry.fuel_consumed,
                telemetry.fuel_limit,
                telemetry.bar_count,
                telemetry.scene_object_count,
                telemetry.alert_count,
            ));
            for entry in &telemetry.logs {
                let tag = match entry.level {
                    aeris_study_sdk::wasm_runtime::WasmStudyLogLevel::Info => "INFO",
                    aeris_study_sdk::wasm_runtime::WasmStudyLogLevel::Warn => "WARN",
                    aeris_study_sdk::wasm_runtime::WasmStudyLogLevel::Error => "ERR",
                };
                lines.push(format!("[{tag}] {}", entry.message));
            }
        }
        for diag in &editor.diagnostics {
            let code = diag.code.as_deref().unwrap_or("STUDY");
            lines.push(format!(
                "{}:{} [{code}] {}",
                diag.line, diag.column, diag.message
            ));
        }
        if !lines.is_empty() {
            let count = lines.len();
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(lines.join("\n")));
            editor.status_message = Some(format!("Copied {count} console line(s) to clipboard"));
            cx.notify();
        }
    }

    pub(super) fn toggle_study_editor_line_numbers(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = self.study_editor.as_mut() {
            editor.view_flags.toggle(EditorViewFlags::LINE_NUMBERS);
            cx.notify();
        }
    }

    pub(super) fn toggle_study_editor_word_wrap(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(editor) = self.study_editor.as_mut() {
            let wrap = editor.view_flags.toggle(EditorViewFlags::WORD_WRAP);
            editor.source_input.update(cx, |input, input_cx| {
                input.set_soft_wrap(wrap, window, input_cx);
            });
            cx.notify();
        }
    }

    pub(super) fn set_study_editor_font_size(&mut self, size: f32, cx: &mut Context<Self>) {
        if let Some(editor) = self.study_editor.as_mut() {
            editor.font_size = size.clamp(11.0, 16.0);
            cx.notify();
        }
    }

    pub(super) fn select_study_editor_project(
        &mut self,
        identifier: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(dialog) = self.study_editor.as_mut() {
            dialog.select_project(identifier, window, cx);
            dialog.popover = StudyEditorPopover::None;
            cx.notify();
        }
    }

    pub(super) fn create_study_editor_project(
        &mut self,
        template: aeris_study_sdk::project::StudyProjectTemplate,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(dialog) = self.study_editor.as_mut() {
            dialog.create_from_template(template, window, cx);
            dialog.popover = StudyEditorPopover::None;
            cx.notify();
        }
    }

    fn prepare_published_script(
        dialog: &mut StudyEditorDialogState,
        summary: &aeris_account_runtime::CloudScriptSummary,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        dialog.popover = StudyEditorPopover::None;
        let existing_id = dialog
            .library
            .iter()
            .find(|p| {
                p.manifest
                    .cloud
                    .as_ref()
                    .is_some_and(|c| c.cloud_id == summary.script_id)
            })
            .map(|p| p.manifest.identifier.clone());
        if let Some(existing_id) = existing_id {
            dialog.select_project(existing_id, window, cx);
            cx.notify();
            return false;
        }
        dialog.busy_label = Some(format!("Loading `{}`...", summary.name));
        dialog.status_message = Some(format!(
            "Fetching `{}` v{}...",
            summary.name,
            summary.latest_version.max(1)
        ));
        true
    }
    pub(super) fn open_published_study_in_editor(
        &mut self,
        summary: &aeris_account_runtime::CloudScriptSummary,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(dialog) = self.study_editor.as_mut() else {
            return;
        };
        if !Self::prepare_published_script(dialog, summary, window, cx) {
            return;
        }
        let store = dialog.store.clone();
        let client = self.lifecycle.community_scripts().clone();
        let is_private = summary.visibility.eq_ignore_ascii_case("private");
        let version = summary.latest_version.max(1);
        let script_id = summary.script_id.clone();
        let script_name = summary.name.clone();
        cx.notify();

        cx.spawn_in(window, async move |app, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let bundle = client
                        .fetch_version(&script_id, version, is_private)
                        .map_err(|error| error.to_string())?;
                    store.save_cloud_bundle(None, &bundle, None)
                })
                .await;

            if let Err(error) = app.update_in(cx, |surface, window, surface_cx| {
                if let Some(dialog) = surface.study_editor.as_mut() {
                    dialog.busy_label = None;
                    match result {
                        Ok(project) => {
                            let id = project.manifest.identifier.clone();
                            match dialog.library.replace_loaded(project) {
                                Ok(()) => {
                                    dialog.select_project(id, window, surface_cx);
                                    dialog.status_message = Some(format!(
                                        "Loaded `{script_name}` v{version} for editing"
                                    ));
                                }
                                Err(error) => {
                                    dialog.status_message =
                                        Some(format!("Failed to open `{script_name}`: {error:?}"));
                                }
                            }
                        }
                        Err(err) => {
                            dialog.status_message =
                                Some(format!("Failed to load `{script_name}`: {err}"));
                        }
                    }
                }
                surface.refresh_active_surface_user_scripts(surface_cx);
                surface_cx.notify();
            }) && app.upgrade().is_some()
            {
                diagnostic!("Study editor could not receive the loaded script: {error}");
            }
        })
        .detach();
    }

    pub(super) fn delete_published_study_permanently(
        &mut self,
        summary: &aeris_account_runtime::CloudScriptSummary,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(dialog) = self.study_editor.as_mut() else {
            return;
        };
        dialog.popover = StudyEditorPopover::None;
        dialog.busy_label = Some(format!("Removing `{}`...", summary.name));
        dialog.status_message = Some(format!(
            "Deleting `{}` permanently from Aeris Cloud...",
            summary.name
        ));
        let store = dialog.store.clone();
        // Local copies linked to the cloud script, named now so the background task removes
        // exactly the projects the user saw when they chose to delete.
        let local_ids: Vec<String> = dialog
            .library
            .iter()
            .filter(|project| {
                project
                    .manifest
                    .cloud
                    .as_ref()
                    .is_some_and(|cloud| cloud.cloud_id == summary.script_id)
            })
            .map(|project| project.manifest.identifier.clone())
            .collect();
        let client = self.lifecycle.community_scripts().clone();
        let script_id = summary.script_id.clone();
        let script_name = summary.name.clone();
        cx.notify();

        cx.spawn_in(window, async move |app, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    client.delete_script(&script_id)?;
                    for local_id in &local_ids {
                        if let Err(error) = store.delete_project(local_id) {
                            diagnostic!("Local copy {local_id} could not be removed: {error}");
                        }
                    }
                    Ok::<_, aeris_account_runtime::CommunityScriptsError>((script_id, local_ids))
                })
                .await;

            if let Err(error) = app.update_in(cx, |surface, window, surface_cx| {
                match result {
                    Ok((deleted_id, local_ids)) => surface.finish_published_study_deletion(
                        &deleted_id,
                        &local_ids,
                        &script_name,
                        window,
                        surface_cx,
                    ),
                    Err(err) => {
                        if let Some(dialog) = surface.study_editor.as_mut() {
                            dialog.busy_label = None;
                            dialog.status_message =
                                Some(format!("Failed to delete `{script_name}`: {err}"));
                        }
                    }
                }
                surface_cx.notify();
            }) && app.upgrade().is_some()
            {
                diagnostic!("Study editor could not receive the script deletion: {error}");
            }
        })
        .detach();
    }

    /// Drops a deleted cloud script and its removed local copies from the editor and caches.
    fn finish_published_study_deletion(
        &mut self,
        deleted_id: &str,
        local_ids: &[String],
        script_name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(dialog) = self.study_editor.as_mut() {
            dialog.busy_label = None;
            dialog
                .published_scripts
                .retain(|script| script.script_id != deleted_id);
            let active_was_removed = dialog
                .selected_id
                .as_ref()
                .is_some_and(|id| local_ids.contains(id));
            for local_id in local_ids {
                dialog.library.delete(local_id);
            }
            dialog.status_message = Some(format!(
                "Permanently deleted `{script_name}` from Aeris Cloud"
            ));
            if active_was_removed {
                let next_selected = dialog
                    .library
                    .iter()
                    .next()
                    .map(|project| project.manifest.identifier.clone());
                if let Some(next_id) = next_selected {
                    dialog.select_project(next_id, window, cx);
                } else {
                    dialog.selected_id = None;
                    dialog.diagnostics.clear();
                    dialog.live_diagnostics.clear();
                    dialog.source_input.update(cx, |input, input_cx| {
                        input.set_value(String::new(), window, input_cx);
                    });
                }
            }
        }
        self.active_surface().update(cx, |ws, ws_cx| {
            ws.scripts
                .community
                .retain(|script| script.script_id != deleted_id);
            ws.refresh_user_scripts_cache(ws_cx);
        });
        self.post_study_editor_notice(notification_center::UserNotice {
            key: notification_center::NoticeKey {
                scope: 0,
                kind: "study_delete",
            },
            severity: notification_center::NoticeSeverity::Info,
            tone: notification_center::NoticeTone::Positive,
            source: notification_center::NoticeSource::Workspace,
            title: "Script deleted from cloud",
            detail: format!(
                "`{script_name}` was delisted and permanently removed from Aeris Cloud."
            ),
            action: None,
            lifetime: notification_center::NoticeLifetime::Timed(Duration::from_secs(5)),
        });
    }

    pub(super) fn validate_and_save_study_editor_project(&mut self, cx: &mut Context<Self>) {
        if let Some(dialog) = self.study_editor.as_mut() {
            dialog.popover = StudyEditorPopover::None;
            dialog.start_build_and_save(cx);
            cx.notify();
        }
    }

    pub(super) fn revert_study_editor_project(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(dialog) = self.study_editor.as_mut() {
            dialog.popover = StudyEditorPopover::None;
            dialog.revert_to_last_good(window, cx);
            cx.notify();
        }
    }

    pub(super) fn delete_study_editor_project(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(dialog) = self.study_editor.as_mut() {
            dialog.popover = StudyEditorPopover::None;
            dialog.delete_selected(window, cx);
            cx.notify();
        }
    }

    pub(super) fn duplicate_study_editor_project(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(dialog) = self.study_editor.as_mut() {
            dialog.popover = StudyEditorPopover::None;
            dialog.duplicate_selected(window, cx);
            cx.notify();
        }
    }

    pub(super) fn export_study_editor_bundle(&mut self, cx: &mut Context<Self>) {
        if let Some(dialog) = self.study_editor.as_mut() {
            dialog.popover = StudyEditorPopover::None;
            dialog.export_selected_bundle(cx);
            cx.notify();
        }
    }

    pub(super) fn import_study_editor_bundle(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(dialog) = self.study_editor.as_mut() {
            dialog.popover = StudyEditorPopover::None;
            dialog.import_bundle_from_clipboard(window, cx);
            cx.notify();
        }
    }

    pub(super) fn run_study_editor_preview_test(&mut self, cx: &mut Context<Self>) {
        if let Some(dialog) = self.study_editor.as_mut() {
            dialog.popover = StudyEditorPopover::None;
            dialog.start_preview_test(cx);
            cx.notify();
        }
    }

    pub(super) fn format_study_editor_source(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(dialog) = self.study_editor.as_mut() {
            dialog.popover = StudyEditorPopover::None;
            dialog.format_current_source(window, cx);
            cx.notify();
        }
    }

    pub(super) fn save_study_editor_snapshot(&mut self, cx: &mut Context<Self>) {
        if let Some(dialog) = self.study_editor.as_mut() {
            dialog.popover = StudyEditorPopover::None;
            dialog.save_current_snapshot(cx);
            cx.notify();
        }
    }

    pub(super) fn restore_study_editor_snapshot(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(dialog) = self.study_editor.as_mut() {
            dialog.popover = StudyEditorPopover::None;
            dialog.restore_latest_snapshot(window, cx);
            cx.notify();
        }
    }

    pub(super) fn add_study_editor_project_to_chart(&mut self, cx: &mut Context<Self>) {
        if let Some(dialog) = self.study_editor.as_mut() {
            dialog.popover = StudyEditorPopover::None;
            dialog.start_build_for_chart(cx);
            cx.notify();
        }
    }

    pub(super) fn attach_compiled_wasm_study_to_chart(
        &mut self,
        identifier: &str,
        revision: u32,
        study: super::workspace_surface::CachedUserWasmStudy,
        cx: &mut Context<Self>,
    ) {
        let status = self.active_surface().update(cx, |surface, surface_cx| {
            surface.attach_compiled_wasm_study_to_chart(identifier, revision, study, surface_cx)
        });
        if let Some(dialog) = self.study_editor.as_mut() {
            dialog.status_message = Some(status);
        }
        cx.notify();
    }

    pub(super) fn insert_study_editor_snippet(
        &mut self,
        snippet: &'static str,
        doc: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(dialog) = self.study_editor.as_mut() {
            dialog.insert_snippet(snippet, doc, window, cx);
            cx.notify();
        }
    }

    pub(super) fn find_in_study_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(dialog) = self.study_editor.as_mut() {
            dialog.find_next_in_source(window, cx);
            cx.notify();
        }
    }

    pub(super) fn jump_to_study_editor_diagnostic(
        &mut self,
        line: u32,
        column: u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(dialog) = self.study_editor.as_mut() {
            dialog.jump_to_diagnostic(line, column, window, cx);
            cx.notify();
        }
    }

    pub(super) fn install_study_editor_rust_dev_pack(&mut self, cx: &mut Context<Self>) {
        if let Some(dialog) = self.study_editor.as_mut() {
            dialog.popover = StudyEditorPopover::None;
            dialog.start_install_rust_dev_pack(cx);
            cx.notify();
        }
    }

    pub(super) fn install_study_editor_dev_pack_target(&mut self, cx: &mut Context<Self>) {
        if let Some(dialog) = self.study_editor.as_mut() {
            dialog.popover = StudyEditorPopover::None;
            dialog.start_install_dev_pack_target(cx);
            cx.notify();
        }
    }

    pub(super) fn clean_study_editor_cache(&mut self, cx: &mut Context<Self>) {
        if let Some(dialog) = self.study_editor.as_mut() {
            dialog.popover = StudyEditorPopover::None;
            dialog.start_clean_dev_pack_cache(cx);
            cx.notify();
        }
    }
}

fn toolchain_verification_notice(
    pane_id: u64,
    status: &StudyDevPackStatus,
    removed: usize,
) -> notification_center::UserNotice {
    let cache_suffix = if removed > 0 {
        format!(" Pruned {removed} stale cache receipt(s).")
    } else {
        String::new()
    };
    let (severity, tone, title, detail) = match status {
        StudyDevPackStatus::Ready { rustc_version, .. } => (
            notification_center::NoticeSeverity::Info,
            notification_center::NoticeTone::Positive,
            "Rust toolchain ready",
            format!("{rustc_version} with wasm32-unknown-unknown target verified.{cache_suffix}"),
        ),
        StudyDevPackStatus::MissingSandboxTarget { rustc_version, .. } => (
            notification_center::NoticeSeverity::Warning,
            notification_center::NoticeTone::Warning,
            "Rust WASM target missing",
            format!(
                "{rustc_version} found, but wasm32-unknown-unknown target is not installed.{cache_suffix}"
            ),
        ),
        StudyDevPackStatus::Unavailable => (
            notification_center::NoticeSeverity::Error,
            notification_center::NoticeTone::Loss,
            "Rust toolchain unavailable",
            format!(
                "Rust compiler (rustc) was not found. Install the Rust Dev Pack from the Study Editor menu.{cache_suffix}"
            ),
        ),
    };
    notification_center::UserNotice {
        key: notification_center::NoticeKey {
            scope: pane_id,
            kind: "study_editor_toolchain",
        },
        severity,
        tone,
        source: notification_center::NoticeSource::Pane(pane_id),
        title,
        detail,
        action: None,
        lifetime: notification_center::NoticeLifetime::Timed(Duration::from_secs(6)),
    }
}

fn toolchain_failure_notice(
    pane_id: u64,
    title: &'static str,
    detail: String,
) -> notification_center::UserNotice {
    notification_center::UserNotice {
        key: notification_center::NoticeKey {
            scope: pane_id,
            kind: "study_editor_toolchain",
        },
        severity: notification_center::NoticeSeverity::Error,
        tone: notification_center::NoticeTone::Loss,
        source: notification_center::NoticeSource::Pane(pane_id),
        title,
        detail,
        action: None,
        lifetime: notification_center::NoticeLifetime::Timed(Duration::from_secs(8)),
    }
}

#[cfg(test)]
mod toolchain_notice_tests {
    use super::*;

    #[test]
    fn toolchain_verification_notice_covers_ready_missing_target_and_unavailable() {
        let ready = toolchain_verification_notice(
            1,
            &StudyDevPackStatus::Ready {
                rustc_version: "rustc 1.85.0".to_string(),
                target_triple: "wasm32-unknown-unknown".to_string(),
            },
            2,
        );
        assert_eq!(ready.tone, notification_center::NoticeTone::Positive);
        assert_eq!(ready.title, "Rust toolchain ready");
        assert!(ready.detail.contains("rustc 1.85.0"));
        assert!(ready.detail.contains("Pruned 2 stale cache receipt(s)."));

        let missing = toolchain_verification_notice(
            1,
            &StudyDevPackStatus::MissingSandboxTarget {
                rustc_version: "rustc 1.85.0".to_string(),
                required_target: "wasm32-unknown-unknown".to_string(),
            },
            0,
        );
        assert_eq!(missing.tone, notification_center::NoticeTone::Warning);
        assert_eq!(missing.title, "Rust WASM target missing");
        assert!(missing.detail.contains("wasm32-unknown-unknown"));

        let unavailable = toolchain_verification_notice(1, &StudyDevPackStatus::Unavailable, 0);
        assert_eq!(unavailable.tone, notification_center::NoticeTone::Loss);
        assert_eq!(unavailable.title, "Rust toolchain unavailable");
    }
}
