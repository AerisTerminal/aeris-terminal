//! Workspace surface.

mod chart_state_codecs;
mod indicator_menu;
mod study_codecs;

pub(super) use chart_state_codecs::{
    THEME_APPEARANCE_COLOR, persisted_chart_appearance, persisted_tpo_settings,
    restored_chart_appearance, restored_chart_axis, restored_chart_legend, restored_tpo_settings,
    runtime_managed_indicator,
};
use chart_state_codecs::{
    big_trades_filter_draft, big_trades_volume_text, chart_order_book_depth,
    chart_study_input_requirements, chart_study_pane, chart_study_plot, chart_study_point_style,
    chart_study_scale, chart_study_threshold, parse_big_trades_minimum_volume,
    parse_volume_average_length, persisted_legacy_indicator_states, persisted_order_flow_settings,
    restored_legacy_indicator_states, restored_order_flow_settings, tpo_period_interval,
    tpo_period_minutes,
};
#[cfg(test)]
use chart_state_codecs::{
    persisted_session_profile_settings, persisted_volume_settings,
    restored_session_profile_settings, restored_volume_settings,
};
pub(super) use indicator_menu::{
    IndicatorMenuEntry, IndicatorMenuGroup, OrderFlowMenuStudy, indicator_menu_scroll_item,
};
pub(super) use study_codecs::{
    default_runtime_study, persisted_output_colors, persisted_study_output_colors,
    runtime_study_setting_value, study_decimal_text, study_display_name,
    study_setting_condition_matches,
};
use study_codecs::{
    default_study_line_width, persisted_runtime_studies, persisted_study_line_width,
    persisted_study_setting_value, runtime_study_registration, runtime_study_uses_current_chart,
    study_setting_input_text, study_setting_value_from_dialog,
};
#[cfg(test)]
use study_codecs::{parse_study_decimal, runtime_study_registration_with_registry};

use super::alerts_controller::AlertsController;
use super::context_panel_controller::ContextPanelController;
use super::order_flow_presenter::{OrderBookDemandChange, OrderFlowPresenter, TapeApply};
use super::pane_chrome_state::{PaneChromeState, TimeframeFlyoutChange};
use super::pane_persistence::PanePersistence;
use super::studies_controller::{StudiesController, StudySettingsRequest};
use super::symbol_entry::SymbolEntry;
use super::*;
use aeris_chart_integration::{ChartTradingSession, TradingSessionCalendar};
use aeris_localization::{tr, tr_count, workspace};
use aeris_observability::diagnostic;
use std::rc::Rc;

#[cfg(feature = "diagnostics")]
#[derive(serde::Serialize)]
struct SnapshotGap {
    start_utc_ns: i64,
    missing_intervals: i64,
}

#[cfg(feature = "diagnostics")]
fn snapshot_gaps(
    timestamps: impl IntoIterator<Item = i64>,
    interval_nanos: i64,
) -> (usize, Vec<SnapshotGap>, bool) {
    const MAXIMUM_RECORDED_GAPS: usize = 32;
    let mut previous: Option<i64> = None;
    let mut count = 0;
    let mut gaps = Vec::with_capacity(MAXIMUM_RECORDED_GAPS);
    for timestamp in timestamps {
        if let Some(start) = previous {
            let distance = timestamp.saturating_sub(start);
            if distance != interval_nanos {
                count += 1;
                if gaps.len() < MAXIMUM_RECORDED_GAPS {
                    gaps.push(SnapshotGap {
                        start_utc_ns: start.saturating_add(interval_nanos),
                        missing_intervals: distance
                            .div_euclid(interval_nanos)
                            .saturating_sub(1)
                            .max(0),
                    });
                }
            }
        }
        previous = Some(timestamp);
    }
    (count, gaps, count > MAXIMUM_RECORDED_GAPS)
}

/// The persisted chart time zone, or the chart default for legacy workspaces without one.
fn restored_chart_time_zone(restored: Option<&WorkspaceChartState>) -> String {
    restored
        .map(|state| state.time_zone.as_str())
        .filter(|time_zone| !time_zone.is_empty())
        .unwrap_or(aeris_chart_integration::DEFAULT_TIME_ZONE)
        .to_string()
}

pub(super) fn restored_chart_trading_visibility(
    restored: Option<&WorkspaceChartState>,
) -> ChartTradingVisibilitySettings {
    ChartTradingVisibilitySettings {
        show_order_management_lines: restored
            .and_then(|state| state.show_order_management_lines)
            .unwrap_or(true),
        show_execution_marks: restored
            .and_then(|state| state.show_execution_marks)
            .unwrap_or(false),
        extend_order_lines_left: restored
            .and_then(|state| state.extend_order_lines_left)
            .unwrap_or(false),
    }
}

struct WorkspaceSurfaceInitialization {
    startup: TerminalStartupState,
    market_worker: MarketDataWorker,
    lifecycle: DesktopLifecycle,
    indicator_input: Entity<InputState>,
    timeframe_input: Entity<InputState>,
    time_zone_input: Entity<InputState>,
    order_quantity: order_quantity::OrderQuantityControls,
    order_ticket: order_ticket::OrderTicketControls,
    chart_chrome: chart_chrome::ChartChromePreferences,
    persistence: PanePersistence,
    interval: ChartInterval,
    symbol_entry: SymbolEntry,
    studies: StudiesController,
    alerts: AlertsController,
    bridge_label: String,
    order_book: Entity<ReadOnlyOrderBookView>,
    context_panel: ContextPanelController,
    chart_time_zone: String,
    chart_trading_visibility: ChartTradingVisibilitySettings,
    chrome_focus: FocusHandle,
    theme: AerisTheme,
}

/// The one timer a pane keeps armed for its earliest study retry deadline. Replacing the task
/// cancels the previous timer, and a timer that still completes retries nothing unless its
/// deadline is the one currently armed.
#[derive(Default)]
pub(super) struct StudyRetryTimer {
    deadline: Option<Instant>,
    task: Option<Task<()>>,
}

fn workspace_surface_from_initialization(init: WorkspaceSurfaceInitialization) -> WorkspaceSurface {
    let trading_pane_token = init.lifecycle.trading_feedback().pane();
    let descriptor = init
        .startup
        .product
        .as_ref()
        .and_then(engine_market_worker::initial_descriptor);
    let initial_provider_display_name = init.startup.product.as_ref().map(|product| {
        engine_market_worker::runtime_provider_display_name(&product.provider).to_string()
    });
    let mut chart_pane_controller = chart_pane_controller::ChartPaneController::default();
    if init.startup.chart.is_some() {
        chart_pane_controller.chart_installed();
    }
    WorkspaceSurface {
        chart: init.startup.chart,
        order_book: init.order_book,
        order_flow: OrderFlowPresenter::default(),
        open_interest_refresh: OpenInterestRefreshState::default(),
        liquidations_refresh: OpenInterestRefreshState::default(),
        context_panel: init.context_panel,
        chart_time_zone: init.chart_time_zone,
        pending_chart_sync_events: VecDeque::new(),
        pending_linked_instrument: None,
        pending_linked_interval: None,
        chrome: PaneChromeState::default(),
        scrolls: WorkspaceScrollHandles::default(),
        chart_state: init.startup.chart_state,
        chart_failure: init.startup.chart_failure,
        theme: init.theme,
        replay_label: init.startup.replay_label,
        worker_label: init.startup.worker_label,
        subscription_id: init.startup.subscription_id,
        bridge_label: init.bridge_label,
        market_worker: init.market_worker,
        lifecycle: init.lifecycle,
        #[cfg(feature = "diagnostics")]
        pending_ui_diagnostics: None,
        connection_state: init.startup.connection_state,
        market_session_status: None,
        provider_transport_rtt_nanos: None,
        trading_pnl: TradingPaneState::default(),
        trading_pane_token,
        order_quantity: init.order_quantity,
        order_ticket: init.order_ticket,
        chart_trading_visibility: init.chart_trading_visibility,
        symbol_entry: init.symbol_entry,
        market_state: WorkspaceMarketState::default(),
        series_message: tr!(workspace::SELECT_SYMBOL_BEFORE_SERIES).to_string(),
        indicator_input: init.indicator_input,
        timeframe_input: init.timeframe_input,
        time_zone_input: init.time_zone_input,
        studies: init.studies,
        study_retry: StudyRetryTimer::default(),
        study_editor: None,
        indicator_settings_dialog: None,
        chrome_focus: init.chrome_focus,
        provider: init.startup.provider,
        product: init.startup.product,
        descriptor,
        pending_descriptor: None,
        restore_descriptor: None,
        provider_display_name: initial_provider_display_name,
        pending_provider_display_name: None,
        restore_provider_display_name: None,
        interval: init.interval,
        chart_pane_controller,
        persistence: init.persistence,
        observed_chart: ObservedChart::default(),
        bar_replay: bar_replay::BarReplayHost::default(),
        recording_replay: recording_replay::RecordingReplayHost::default(),
        pending_chart_context_menu: None,
        pending_pane_activate: PaneActivationRequest::None,
        pending_settings_request: None,
        pending_study_remove_request: None,
        resource_class: ConsumerResourceClass::Foreground,
        chart_chrome: init.chart_chrome,
        retained_chart_presentation: RetainedChartPresentation::default(),
        alerts: init.alerts,
        #[cfg(feature = "diagnostics")]
        foreground_interactions: ForegroundInteractionDiagnostics::default(),
        #[cfg(feature = "diagnostics")]
        live_evidence_enabled: std::env::var_os("AERIS_LIVE_EVIDENCE").is_some(),
        #[cfg(feature = "diagnostics")]
        live_evidence_publications: 0,
    }
}

fn restore_price_alerts(
    restored_chart_state: Option<&WorkspaceChartState>,
    market_worker: &MarketDataWorker,
) -> AlertsController {
    let alerts = restored_chart_state
        .map(|state| state.price_alerts.clone())
        .unwrap_or_default();
    let installed = alerts.is_empty()
        || market_worker
            .try_replace_price_alerts(runtime_price_alerts(&alerts))
            .is_ok();
    AlertsController::restore(alerts, installed)
}

fn chart_bridge_label(chart: Option<&Entity<AerisChartView>>, cx: &App) -> String {
    chart.map_or_else(
        || "bridge awaiting snapshot".to_string(),
        |chart| bridge_status(chart.read(cx).replay_bridge_metrics()),
    )
}

/// Only a provider calendar that positively reports the product's session as closed stops the
/// bar countdown; an unknown or missing calendar (e.g. providers without one) keeps it running.
fn chart_market_trading(
    status: Option<&aeris_market_runtime::MarketSessionStatus>,
    product: Option<&InstallProviderInstrument>,
) -> bool {
    !status.is_some_and(|status| {
        status.phase == aeris_market_runtime::MarketSessionPhase::Closed
            && product.is_some_and(|product| product.instrument_id == status.instrument_id)
    })
}

const NANOS_PER_SECOND: i64 = 1_000_000_000;

/// The chart instrument's trading days for its session profiles, projected by the market
/// runtime's provider-neutral calendar from the instrument's contract hours or venue.
struct InstrumentTradingCalendar {
    instrument: InstallProviderInstrument,
}

impl TradingSessionCalendar for InstrumentTradingCalendar {
    fn sessions(
        &self,
        from_unix_seconds: i64,
        to_unix_seconds: i64,
        limit: usize,
    ) -> Vec<ChartTradingSession> {
        aeris_market_runtime::MarketService::trading_sessions(
            &self.instrument,
            from_unix_seconds.saturating_mul(NANOS_PER_SECOND),
            to_unix_seconds.saturating_mul(NANOS_PER_SECOND),
            limit,
        )
        .into_iter()
        .map(|session| ChartTradingSession {
            open_unix_seconds: session.open_unix_nanos.div_euclid(NANOS_PER_SECOND),
            close_unix_seconds: session.close_unix_nanos.div_euclid(NANOS_PER_SECOND),
        })
        .collect()
    }
}

fn chart_trading_calendar(
    product: Option<&InstallProviderInstrument>,
) -> Option<Rc<dyn TradingSessionCalendar>> {
    product.map(|instrument| {
        Rc::new(InstrumentTradingCalendar {
            instrument: instrument.clone(),
        }) as Rc<dyn TradingSessionCalendar>
    })
}

fn order_flow_aggregation(interval: ChartInterval) -> OrderFlowAggregation {
    match interval.aggregation() {
        ChartAggregation::Trades(count) => OrderFlowAggregation::Trades(count.get()),
        ChartAggregation::FixedSeconds(seconds) => {
            OrderFlowAggregation::TimeMicros(u64::from(seconds.get()).saturating_mul(1_000_000))
        }
        // Aeris Charts B3 supports fixed-time, trade-count, and volume
        // footprint bars. The platform month interval therefore uses the
        // existing deterministic 30-day presentation bucket without changing
        // provider history semantics.
        ChartAggregation::CalendarMonth => OrderFlowAggregation::TimeMicros(
            30_u64
                .saturating_mul(24)
                .saturating_mul(60)
                .saturating_mul(60)
                .saturating_mul(1_000_000),
        ),
    }
}

/// Keeps each pane's chart in sync with its own per-pane entries in the layout's drawing set:
/// every pane publishes its chart's committed edits under its own `pane_id`, then imports its own
/// saved drawings on load or symbol switch without mirroring drawings across separate panes.
/// Returns whether the set changed.
pub(super) fn sync_layout_drawings<'a>(
    panes: &(impl Iterator<Item = (u64, &'a Entity<WorkspaceSurface>)> + Clone),
    drawings: &mut LayoutDrawings,
    cx: &mut App,
) -> bool {
    let mut changed = false;
    for (pane_id, pane) in panes.clone() {
        changed |= pane.update(cx, |surface, cx| {
            surface.publish_layout_drawings(pane_id, drawings, cx)
        });
    }
    for (pane_id, pane) in panes.clone() {
        pane.update(cx, |surface, cx| {
            surface.import_layout_drawings(pane_id, drawings, cx);
        });
    }
    changed
}

pub(super) const fn persisted_chart_legend(
    legend: ChartLegendOptions,
) -> WorkspaceChartLegendState {
    WorkspaceChartLegendState {
        show_symbol: Some(legend.symbol),
        show_symbol_values: Some(legend.symbol_values),
        show_indicators: Some(legend.indicators),
        show_indicator_values: Some(legend.indicator_values),
        show_symbol_logo: Some(legend.symbol_logo),
        indicators_collapsed: Some(legend.indicators_collapsed),
    }
}

/// The volume settings a dialog shows, or why its typed length cannot be used.
fn volume_dialog_settings(dialog: &VolumeDialogState, cx: &App) -> Result<VolumeSettings, String> {
    let length = parse_volume_average_length(dialog.average_length.read(cx).value().as_ref())?;
    let mut settings = dialog.draft.clone();
    settings.average.length = length;
    Ok(settings)
}

/// The filter a big-trades dialog shows, or why its typed minimum cannot be used.
fn big_trades_dialog_filter(
    dialog: &BigTradesDialogState,
    cx: &App,
) -> Result<BigTradesFilter, String> {
    match dialog.intensity {
        Some(intensity) => Ok(BigTradesFilter::Auto { intensity }),
        None => parse_big_trades_minimum_volume(dialog.minimum_volume.read(cx).value().as_ref())
            .map(|minimum_volume| BigTradesFilter::Fixed { minimum_volume }),
    }
}

/// Runs a settings dialog's `preview` each time `input`'s text changes, so typed values reach
/// the chart while they are typed.
pub(super) fn preview_on_change(
    input: &Entity<InputState>,
    window: &mut Window,
    cx: &mut Context<WorkspaceSurface>,
    preview: fn(&mut WorkspaceSurface, &mut Context<WorkspaceSurface>),
) -> gpui::Subscription {
    let surface = cx.entity().downgrade();
    window.subscribe(input, cx, move |_, event: &InputEvent, _, cx| {
        if matches!(event, InputEvent::Change) {
            // A surface already gone has no dialog left to preview.
            surface.update(cx, preview).unwrap_or(());
        }
    })
}

fn restored_workspace_records(
    restored_chart_state: Option<&WorkspaceChartState>,
    market_worker: &MarketDataWorker,
) -> (StudiesController, AlertsController) {
    let studies = StudiesController::restore(persisted_runtime_studies(restored_chart_state));
    let alerts = restore_price_alerts(restored_chart_state, market_worker);
    (studies, alerts)
}

fn initialize_restored_chart(
    chart: Option<&Entity<AerisChartView>>,
    chart_chrome: chart_chrome::ChartChromePreferences,
    cx: &mut Context<WorkspaceSurface>,
) {
    initialize_chart_chrome(chart, chart_chrome, cx);
    observe_chart(chart, cx);
}

/// Pane heights as a multiple of the main pane, in basis points; zero is never written.
fn persisted_pane_heights(heights: &[ChartPaneHeight]) -> Vec<WorkspaceChartPaneHeightState> {
    heights
        .iter()
        .filter_map(|height| {
            let share_basis_points = (height.share * 10_000.0).round().to_u32()?;
            (share_basis_points > 0).then(|| WorkspaceChartPaneHeightState {
                content: height.content.identifier(),
                share_basis_points,
            })
        })
        .collect()
}

/// Saved pane heights the chart understands; unknown pane contents and zero heights are skipped.
fn restored_pane_heights(saved: &[WorkspaceChartPaneHeightState]) -> Vec<ChartPaneHeight> {
    saved
        .iter()
        .filter(|height| height.share_basis_points > 0)
        .filter_map(|height| {
            Some(ChartPaneHeight {
                content: ChartPaneContent::from_identifier(&height.content)?,
                share: f64::from(height.share_basis_points) / 10_000.0,
            })
        })
        .collect()
}

impl WorkspaceSurface {
    /// Writes pane-owned presentation choices to the same document whether the chart is
    /// loaded or still waiting for a covering snapshot.
    fn persist_pane_fields(&self, state: &mut WorkspaceChartState) {
        state.time_zone.clone_from(&self.chart_time_zone);
        state.show_order_management_lines =
            Some(self.chart_trading_visibility.show_order_management_lines);
        state.show_execution_marks = Some(self.chart_trading_visibility.show_execution_marks);
        state.extend_order_lines_left = Some(self.chart_trading_visibility.extend_order_lines_left);
        self.context_panel.persist_into(state);
    }

    fn pane_presentation(&self, saved: Option<&WorkspaceChartState>) -> PanePresentation {
        let mut state = saved.cloned().unwrap_or_default();
        self.persist_pane_fields(&mut state);
        PanePresentation {
            state,
            has_saved_chart: saved.is_some(),
        }
    }
}

/// One snapshot of the pane's chart preferences. Pane-owned choices override a
/// retained chart document before either the startup or replacement chart sees it.
struct PanePresentation {
    state: WorkspaceChartState,
    has_saved_chart: bool,
}

impl PanePresentation {
    fn apply(&self, chart: &Entity<AerisChartView>, cx: &mut Context<WorkspaceSurface>) -> bool {
        let state = &self.state;
        let indicators = restored_legacy_indicator_states(&state.indicators);
        let chart_type = ChartType::from_identifier(&state.chart_type);
        let price_axis = state.price_axis.as_ref().and_then(|axis| {
            Some(PriceAxisMenuState {
                flags: u16::try_from(axis.flags).ok()?,
                mode: u8::try_from(axis.mode).ok()?.min(3),
                left: axis.left,
                precision: axis.precision.and_then(|value| u8::try_from(value).ok()),
            })
        });
        let crosshair_mode = u8::try_from(state.crosshair_mode)
            .ok()
            .filter(|mode| *mode <= 3);
        let appearance = state.appearance.as_ref().and_then(|appearance| {
            Some((
                restored_chart_appearance(appearance)?,
                restored_chart_axis(appearance),
            ))
        });
        let order_flow = state
            .order_flow
            .as_ref()
            .and_then(restored_order_flow_settings);
        let legend = restored_chart_legend(state.legend);
        let pane_heights = restored_pane_heights(&state.pane_heights);
        let tpo = state
            .tpo
            .as_ref()
            .and_then(restored_tpo_settings)
            .unwrap_or_default();
        chart.update(cx, |chart, _| {
            let mut failed = chart.set_time_zone(&state.time_zone).is_err();
            failed |= chart
                .set_order_lines_extend_left(state.extend_order_lines_left.unwrap_or(false))
                .is_err();
            if !self.has_saved_chart {
                return failed;
            }
            chart.set_legend_options(legend);
            if let Some(order_flow) = order_flow {
                failed |= chart.set_order_flow_settings(order_flow).is_err();
            }
            // Before the chart type, so a restored TPO chart is drawn once with its settings.
            chart.set_tpo_settings(tpo);
            if let Some(chart_type) = chart_type {
                chart.set_chart_type(chart_type);
            }
            if let Some((appearance, axis)) = &appearance {
                chart.set_appearance_settings(appearance);
                chart.set_axis_appearance(axis);
            }
            failed |= chart.restore_indicator_states(&indicators).is_err();
            chart.restore_pane_heights(&pane_heights);
            if let Some(price_axis) = price_axis {
                chart.restore_price_axis_menu_state(price_axis);
            }
            if let Some(mode) = crosshair_mode {
                chart.set_crosshair_mode(mode);
            }
            failed
        })
    }
}

impl WorkspaceSurface {
    pub(super) const fn take_chart_persistence_dirty(&mut self) -> bool {
        self.persistence.take_dirty()
    }

    /// State to persist while no chart has data to read from (startup, or a symbol or timeframe
    /// switch still loading). The restored snapshot is consumed by the first chart, so a switch
    /// falls back to the presentation retained from the chart it is replacing; either way the
    /// surface-owned time zone is kept, so a save mid-load never resets the pane.
    fn unloaded_chart_state(&self) -> Option<WorkspaceChartState> {
        self.persistence
            .saved_chart()
            .or(self.retained_chart_presentation.chart_state.as_ref())
            .cloned()
            .map(|mut state| {
                self.persist_pane_fields(&mut state);
                state.instrument_drawings.clear();
                state.chart_state_json.clear();
                state.locked_drawing_ids.clear();
                state
            })
    }

    pub(super) fn workspace_chart_state(&self, cx: &App) -> Option<WorkspaceChartState> {
        let Some(chart) = self.chart.as_ref() else {
            return self.unloaded_chart_state();
        };
        let chart = chart.read(cx);
        if !chart.has_market_data() {
            return self.unloaded_chart_state();
        }
        let price_axis = chart
            .price_axis_menu_state(0, false)
            .or_else(|| chart.price_axis_menu_state(0, true))
            .map(|state| WorkspacePriceAxisState {
                flags: u32::from(state.flags),
                mode: u32::from(state.mode),
                left: state.left,
                precision: state.precision.map(u32::from),
            });
        let indicators = persisted_legacy_indicator_states(chart.indicator_states());
        let studies = self
            .studies
            .persisted_states(|study_id| chart.study_visible(study_id.get()));
        let mut state = WorkspaceChartState {
            chart_type: chart.chart_type().identifier().to_string(),
            chart_state_json: String::new(),
            indicators,
            price_axis,
            locked_drawing_ids: Vec::new(),
            crosshair_mode: u32::from(chart.crosshair_mode()),
            price_alerts: self.alerts.alerts().to_vec(),
            studies,
            appearance: Some(persisted_chart_appearance(
                &chart.appearance_settings(),
                &chart.axis_appearance(),
            )),
            order_flow: Some(persisted_order_flow_settings(chart.order_flow_settings())),
            legend: Some(persisted_chart_legend(chart.legend_options())),
            pane_heights: persisted_pane_heights(&chart.pane_heights()),
            tpo: Some(persisted_tpo_settings(chart.tpo_settings())),
            ..WorkspaceChartState::default()
        };
        self.persist_pane_fields(&mut state);
        Some(state)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        cx: &mut Context<Self>,
        startup: MarketWorkerStartup,
        market_worker: MarketDataWorker,
        lifecycle: DesktopLifecycle,
        symbol_input: Option<Entity<InputState>>,
        indicator_input: Entity<InputState>,
        timeframe_input: Entity<InputState>,
        time_zone_input: Entity<InputState>,
        order_quantity: order_quantity::OrderQuantityControls,
        order_ticket: order_ticket::OrderTicketControls,
        chart_chrome: chart_chrome::ChartChromePreferences,
        restored_chart_state: Option<WorkspaceChartState>,
    ) -> Self {
        let theme = AerisTheme::initial();
        let MarketWorkerStartup::Loading(ref loading) = startup;
        let interval = loading.interval;
        let restored_viewport = loading.restored_viewport;
        let symbol_entry = SymbolEntry::new(
            SymbolBrowser::new(chart_chrome.symbol_search_scope),
            symbol_input,
        );
        let startup_state = terminal_startup_state(startup);
        let (studies, alerts) =
            restored_workspace_records(restored_chart_state.as_ref(), &market_worker);
        initialize_restored_chart(startup_state.chart.as_ref(), chart_chrome, cx);
        replace_chart_price_alert_lines(
            startup_state.chart.as_ref(),
            alerts.alerts(),
            startup_state.product.as_ref(),
            cx,
        );
        let bridge_label = chart_bridge_label(startup_state.chart.as_ref(), cx);
        let order_queues_offered = super::provider_order_queues_available(startup_state.provider);
        let order_book = cx.new(move |cx| {
            let mut order_book = ReadOnlyOrderBookView::new(theme);
            order_book.set_order_queues_offered(order_queues_offered, cx);
            order_book
        });
        let context_panel = ContextPanelController::restore(
            lifecycle.context_view(),
            restored_chart_state.as_ref(),
        );
        let chart_time_zone = restored_chart_time_zone(restored_chart_state.as_ref());
        let chart_trading_visibility =
            restored_chart_trading_visibility(restored_chart_state.as_ref());
        workspace_surface_from_initialization(WorkspaceSurfaceInitialization {
            startup: startup_state,
            market_worker,
            lifecycle,
            indicator_input,
            timeframe_input,
            time_zone_input,
            order_quantity,
            order_ticket,
            chart_chrome,
            persistence: PanePersistence::restore(restored_chart_state, restored_viewport),
            interval,
            symbol_entry,
            studies,
            alerts,
            bridge_label,
            order_book,
            context_panel,
            chart_time_zone,
            chart_trading_visibility,
            chrome_focus: cx.focus_handle().tab_stop(true),
            theme,
        })
    }

    /// The empty startup chart is created before the pane notice subscription exists. Apply
    /// its fallible settings only once that subscription is wired; later snapshot charts use
    /// `install_snapshot_chart` and its existing chart-restore notice.
    pub(super) fn apply_initial_chart_settings(&mut self, cx: &mut Context<Self>) {
        let Some(chart) = self.chart.as_ref() else {
            return;
        };
        let failed = self.pane_presentation(None).apply(chart, cx);
        if failed {
            Self::post_chart_restore_failure(cx);
        } else {
            Self::clear_indicator_failure("chart_restore", cx);
        }
    }

    fn post_chart_restore_failure(cx: &mut Context<Self>) {
        cx.emit(PaneNoticeEvent::Post(notification_center::UserNotice {
            key: notification_center::NoticeKey {
                scope: cx.entity_id().as_u64(),
                kind: "chart_restore",
            },
            severity: notification_center::NoticeSeverity::Error,
            tone: notification_center::NoticeTone::Loss,
            source: notification_center::NoticeSource::Pane(cx.entity_id().as_u64()),
            title: tr!(workspace::CHART_RESTORE_FAILED_TITLE),
            detail: tr!(workspace::CHART_RESTORE_FAILED_DETAIL).into(),
            action: None,
            lifetime: notification_center::NoticeLifetime::UntilCleared,
        }));
        cx.notify();
    }

    pub(super) fn retire_market_worker(&mut self, cx: &App) {
        if let Some(retirement) = self.market_worker.begin_retirement() {
            self.lifecycle.retire_market_worker(retirement, cx);
        }
    }

    pub(super) fn set_market_resource_class(
        &mut self,
        resource_class: ConsumerResourceClass,
        cx: &mut Context<Self>,
    ) {
        self.resource_class = resource_class;
        let key = notification_center::NoticeKey {
            scope: cx.entity_id().as_u64(),
            kind: "market_resource_class",
        };
        match self
            .market_worker
            .try_set_market_resource_class(resource_class)
        {
            Ok(()) => cx.emit(PaneNoticeEvent::Clear(key)),
            Err(TrySendError::Disconnected(_))
                if resource_class == ConsumerResourceClass::Detached =>
            {
                // The retiring pane has already lost its receiver; shutdown still
                // retires the consumer through the lifecycle owner.
                cx.emit(PaneNoticeEvent::Clear(key));
            }
            Err(TrySendError::Full(_)) if resource_class == ConsumerResourceClass::Detached => {
                diagnostic!("Detached pane market demand queue was full during retirement");
                cx.emit(PaneNoticeEvent::Clear(key));
            }
            Err(error) => {
                diagnostic!("Pane market demand could not be updated: {error}");
                cx.emit(PaneNoticeEvent::Post(notification_center::UserNotice {
                    key,
                    severity: notification_center::NoticeSeverity::Warning,
                    tone: notification_center::NoticeTone::Warning,
                    source: notification_center::NoticeSource::Pane(cx.entity_id().as_u64()),
                    title: tr!(workspace::MARKET_DEMAND_UNAVAILABLE_TITLE),
                    detail: tr!(workspace::MARKET_DEMAND_UNAVAILABLE_DETAIL).into(),
                    action: None,
                    lifetime: notification_center::NoticeLifetime::UntilCleared,
                }));
            }
        }
    }

    pub(super) fn set_market_message_wake(&self, wake: Arc<dyn Fn() + Send + Sync>) {
        self.market_worker.set_message_wake(wake);
    }

    pub(super) fn should_poll_market(&self) -> bool {
        self.resource_class == ConsumerResourceClass::Foreground
    }

    pub(super) fn available_intervals(&self) -> &'static [ChartInterval] {
        super::provider_intervals(self.provider)
    }

    pub(super) fn quick_timeframe_matches(&self, cx: &App) -> Vec<ChartInterval> {
        let query = self.timeframe_input.read(cx).value();
        self.available_intervals()
            .iter()
            .copied()
            .filter(|interval| interval.matches_typeahead(query.as_ref()))
            .collect()
    }

    fn sync_timeframe_menu_selection(&mut self) {
        self.chrome.reset_timeframe_flyout();
        let selected_group = timeframe_interval_group(self.selected_interval());
        self.chrome.set_selection(
            timeframe_menu_groups(self.available_intervals())
                .iter()
                .position(|group| *group == selected_group)
                .unwrap_or(0),
        );
    }

    pub(super) fn open_timeframe_group(
        &mut self,
        group: TimeframeMenuGroup,
        from_keyboard: bool,
        cx: &mut Context<Self>,
    ) {
        match self.chrome.show_timeframe_flyout(group, from_keyboard) {
            TimeframeFlyoutChange::Opened => {
                self.chrome.set_selection(
                    timeframe_group_intervals(group, self.available_intervals())
                        .iter()
                        .position(|interval| *interval == self.selected_interval())
                        .unwrap_or(0),
                );
                cx.notify();
            }
            TimeframeFlyoutChange::Navigation => cx.notify(),
            TimeframeFlyoutChange::Unchanged => {}
        }
    }

    fn arm_timeframe_flyout_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let token = self.chrome.arm_timeframe_flyout_close();
        cx.spawn_in(window, async move |app, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(120))
                .await;
            if let Err(error) = app.update_in(cx, |app, _, app_cx| {
                if app.chrome.timeframe_flyout_close_due(token) {
                    app.close_timeframe_flyout(app_cx);
                }
            }) && app.upgrade().is_some()
            {
                diagnostic!("Live pane timeframe flyout close could not reach its window: {error}");
            }
        })
        .detach();
    }

    pub(super) fn hover_timeframe_menu_region(
        &mut self,
        hovered: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if hovered {
            self.chrome.enter_timeframe_menu_region();
        } else if self.chrome.leave_timeframe_menu_region() {
            self.arm_timeframe_flyout_close(window, cx);
        }
    }

    fn close_timeframe_flyout(&mut self, cx: &mut Context<Self>) {
        let Some(group) = self.chrome.close_timeframe_flyout() else {
            return;
        };
        self.chrome.set_selection(
            timeframe_menu_groups(self.available_intervals())
                .iter()
                .position(|item| *item == group)
                .unwrap_or(0),
        );
        cx.notify();
    }

    fn timeframe_menu_keyboard_count(&self) -> usize {
        if let Some(group) = self.chrome.timeframe_flyout() {
            timeframe_group_intervals(group, self.available_intervals()).len()
        } else {
            timeframe_menu_groups(self.available_intervals()).len()
        }
    }

    fn sync_chart_type_menu_selection(&mut self, cx: &App) {
        let selected = self.chart_type(cx);
        self.chrome.set_selection(
            super::provider_chart_types(self.provider)
                .iter()
                .position(|chart_type| *chart_type == selected)
                .unwrap_or(0),
        );
    }

    fn apply_highlighted_chart_type(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(chart_type) = super::provider_chart_types(self.provider)
            .get(self.chrome.selection())
            .copied()
        {
            self.set_chart_type(chart_type, cx);
            self.close_chrome_overlay(window, cx);
        }
    }

    pub(super) fn time_zone_matches(&self, cx: &App) -> Vec<&'static str> {
        let query = self
            .time_zone_input
            .read(cx)
            .value()
            .trim()
            .to_ascii_lowercase();
        let utc_seconds = self
            .lifecycle
            .clock()
            .wall_unix_nanos()
            .div_euclid(1_000_000_000);
        AerisChartView::supported_time_zones()
            .iter()
            .copied()
            .filter(|zone| {
                if query.is_empty() {
                    return true;
                }
                let normalized = zone.replace(['_', '/'], " ").to_ascii_lowercase();
                let badge = AerisChartView::time_zone_badge_label(zone, utc_seconds)
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                zone.to_ascii_lowercase().contains(&query)
                    || normalized.contains(&query)
                    || badge.contains(&query)
            })
            .collect()
    }

    /// The selected chart time zone, owned by the surface so it reads correctly before the
    /// chart is created and across chart replacement.
    pub(super) fn chart_time_zone_id(&self) -> &str {
        &self.chart_time_zone
    }

    /// Header clock in the pane's selected zone. It needs no chart, so it shows at startup.
    pub(super) fn chart_time_zone_clock(&self) -> String {
        let utc_seconds = self
            .lifecycle
            .clock()
            .wall_unix_nanos()
            .div_euclid(1_000_000_000);
        AerisChartView::time_zone_clock_label_for(&self.chart_time_zone, utc_seconds)
    }

    fn sync_time_zone_menu_selection(&mut self, cx: &App) {
        let selected = self.chart_time_zone_id();
        let selection = self
            .time_zone_matches(cx)
            .iter()
            .position(|zone| *zone == selected)
            .unwrap_or(0);
        self.chrome.set_selection(selection);
    }

    pub(super) fn set_chart_time_zone(&mut self, time_zone: &str, cx: &mut Context<Self>) -> bool {
        if !aeris_chart_integration::TRADINGVIEW_TIME_ZONES.contains(&time_zone) {
            Self::post_indicator_failure(
                "chart_time_zone",
                tr!(workspace::CHART_SETTINGS_UNAVAILABLE),
                tr!(workspace::CHART_TIME_ZONE_UNSUPPORTED),
                cx,
            );
            return false;
        }
        if let Some(chart) = &self.chart
            && chart
                .update(cx, |chart, chart_cx| {
                    let changed = chart.set_time_zone(time_zone)?;
                    if changed {
                        chart_cx.notify();
                    }
                    Ok::<_, String>(changed)
                })
                .is_err()
        {
            Self::post_indicator_failure(
                "chart_time_zone",
                tr!(workspace::CHART_SETTINGS_UNAVAILABLE),
                tr!(workspace::CHART_TIME_ZONE_FAILED),
                cx,
            );
            return false;
        }
        Self::clear_indicator_failure("chart_time_zone", cx);
        if self.chart_time_zone != time_zone {
            self.chart_time_zone = time_zone.to_string();
            self.persistence.mark_dirty();
            cx.notify();
        }
        true
    }

    pub(super) fn post_indicator_failure(
        kind: &'static str,
        title: &'static str,
        detail: &'static str,
        cx: &mut Context<Self>,
    ) {
        cx.emit(PaneNoticeEvent::Post(notification_center::UserNotice {
            key: notification_center::NoticeKey {
                scope: cx.entity_id().as_u64(),
                kind,
            },
            severity: notification_center::NoticeSeverity::Warning,
            tone: notification_center::NoticeTone::Warning,
            source: notification_center::NoticeSource::Pane(cx.entity_id().as_u64()),
            title,
            detail: detail.into(),
            action: None,
            lifetime: notification_center::NoticeLifetime::UntilCleared,
        }));
        cx.notify();
    }

    pub(super) fn clear_indicator_failure(kind: &'static str, cx: &mut Context<Self>) {
        cx.emit(PaneNoticeEvent::Clear(notification_center::NoticeKey {
            scope: cx.entity_id().as_u64(),
            kind,
        }));
    }

    fn post_study_failure(detail: &'static str, cx: &mut Context<Self>) {
        Self::post_indicator_failure("study", tr!(workspace::STUDY_UNAVAILABLE), detail, cx);
    }

    pub(super) fn apply_highlighted_time_zone(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(time_zone) = self
            .time_zone_matches(cx)
            .get(self.chrome.selection())
            .copied()
            && self.set_chart_time_zone(time_zone, cx)
        {
            self.close_chrome_overlay(window, cx);
        }
    }

    pub(super) fn sync_quick_timeframe_selection(&mut self, cx: &App) {
        let query = self.timeframe_input.read(cx).value();
        let intervals = self.quick_timeframe_matches(cx);
        let selection = intervals
            .iter()
            .position(|interval| interval.label() == query.as_ref())
            .or_else(|| {
                intervals
                    .iter()
                    .position(|interval| *interval == self.selected_interval())
            })
            .unwrap_or(0);
        self.chrome.set_selection(selection);
    }

    /// Applies the typed quick timeframe. A query that matches no offered interval, or an
    /// interval this surface refuses (plan limit, no market), keeps the popup open and shows
    /// why instead of closing silently.
    pub(super) fn submit_quick_timeframe(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let query = self.timeframe_input.read(cx).value().to_string();
        let intervals = self.quick_timeframe_matches(cx);
        if intervals.is_empty() {
            let message = tr!(workspace::QUICK_TIMEFRAME_UNAVAILABLE, query = query);
            self.chrome.reject_quick_timeframe(query, message);
            cx.notify();
            return;
        }
        self.apply_highlighted_interval(&intervals, window, cx);
        if self.chrome.is_overlay_open(ChromeOverlay::QuickTimeframe) {
            let message = if self.series_message.is_empty() {
                tr!(workspace::TIMEFRAME_APPLY_FAILED).to_string()
            } else {
                self.series_message.clone()
            };
            self.chrome.reject_quick_timeframe(query, message);
            cx.notify();
        }
    }

    pub(super) fn apply_highlighted_interval(
        &mut self,
        intervals: &[ChartInterval],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(interval) = intervals.get(self.chrome.selection()).copied()
            && self.select_interval(interval, cx)
        {
            self.close_chrome_overlay(window, cx);
        }
    }

    pub(super) fn selected_interval(&self) -> ChartInterval {
        self.interval
    }

    /// Whether the account's plan offers `interval`.
    fn plan_offers_interval(interval: ChartInterval) -> bool {
        aeris_desktop::account::plan_policy().extended_timeframes
            || matches!(
                interval,
                ChartInterval::Minute1
                    | ChartInterval::Minute2
                    | ChartInterval::Minute3
                    | ChartInterval::Minute5
                    | ChartInterval::Minute10
                    | ChartInterval::Minute15
                    | ChartInterval::Minute30
                    | ChartInterval::Minute45
                    | ChartInterval::Hour1
                    | ChartInterval::Hour2
                    | ChartInterval::Hour3
                    | ChartInterval::Hour4
                    | ChartInterval::Hour6
                    | ChartInterval::Hour8
                    | ChartInterval::Hour12
                    | ChartInterval::Day1
            )
    }

    pub(super) fn select_interval(
        &mut self,
        interval: ChartInterval,
        cx: &mut Context<Self>,
    ) -> bool {
        let interval = self.tpo_interval_for_selection(interval, cx);
        if !Self::plan_offers_interval(interval) {
            self.series_message = tr!(workspace::TIMEFRAME_REQUIRES_PLAN).to_string();
            Self::post_indicator_failure(
                "series_selection",
                tr!(workspace::TIMEFRAME_UNAVAILABLE),
                tr!(workspace::TIMEFRAME_REQUIRES_PLAN_NOTICE),
                cx,
            );
            cx.notify();
            return false;
        }
        #[cfg(feature = "diagnostics")]
        let started = Instant::now();
        let selected = (|| {
            if self.interval == interval && self.chart_pane_controller.pending_interval().is_none()
            {
                return true;
            }
            if self.chart_pane_controller.pending_interval() == Some(interval) {
                return true;
            }
            let Some(product) = self.product.clone() else {
                self.series_message = tr!(workspace::SELECT_MARKET_BEFORE_TIMEFRAME).into();
                Self::post_indicator_failure(
                    "series_selection",
                    tr!(workspace::TIMEFRAME_UNAVAILABLE),
                    tr!(workspace::SELECT_MARKET_BEFORE_TIMEFRAME),
                    cx,
                );
                cx.notify();
                return false;
            };
            let Ok(sequence) = self.market_worker.try_select_instrument(product, interval) else {
                self.series_message = tr!(
                    workspace::INTERVAL_HISTORY_FAILED,
                    interval = interval.label()
                );
                Self::post_indicator_failure(
                    "series_selection",
                    tr!(workspace::TIMEFRAME_UNAVAILABLE),
                    tr!(workspace::MARKET_HISTORY_FAILED),
                    cx,
                );
                cx.notify();
                return false;
            };
            self.pending_linked_interval = Some(interval);
            self.chart_pane_controller.request(sequence);
            self.chart_pane_controller
                .set_pending_target(sequence, interval, None);
            self.chart_state = ChartState::Loading;
            self.clear_chart_failure(cx);
            Self::clear_indicator_failure("series_selection", cx);
            self.series_message.clear();
            cx.notify();
            true
        })();
        #[cfg(feature = "diagnostics")]
        self.foreground_interactions
            .record_interval_selection(elapsed_nanos(started));
        selected
    }

    pub(super) fn select_installed_instrument(
        &mut self,
        instrument: &InstallProviderInstrument,
        cx: &mut Context<Self>,
    ) -> bool {
        self.select_installed_instrument_on(instrument, self.interval, cx)
    }

    /// Selects `instrument` on `interval`, or the nearest timeframe its provider offers, as a
    /// scan match opens on the timeframe it was found on. A chart already showing the
    /// instrument only changes timeframe.
    pub(super) fn select_installed_instrument_on(
        &mut self,
        instrument: &InstallProviderInstrument,
        interval: ChartInterval,
        cx: &mut Context<Self>,
    ) -> bool {
        let requested = super::instrument_interval(instrument, interval);
        let interval = if Self::plan_offers_interval(requested) {
            requested
        } else {
            super::instrument_interval(instrument, self.interval)
        };
        if self.product.as_ref().is_some_and(|current| {
            current.provider == instrument.provider
                && current.instrument_id == instrument.instrument_id
        }) && self.chart_pane_controller.pending_product().is_none()
        {
            return interval == self.interval || self.select_interval(interval, cx);
        }
        if self
            .chart_pane_controller
            .pending_product()
            .is_some_and(|pending| {
                pending.provider == instrument.provider
                    && pending.instrument_id == instrument.instrument_id
            })
        {
            return true;
        }
        let Ok(sequence) = self
            .market_worker
            .try_select_instrument(instrument.clone(), interval)
        else {
            Self::post_indicator_failure(
                "series_selection",
                tr!(workspace::MARKET_HISTORY_UNAVAILABLE),
                tr!(workspace::MARKET_HISTORY_FAILED),
                cx,
            );
            cx.notify();
            return false;
        };
        self.pending_linked_instrument = Some(instrument.clone());
        self.chart_pane_controller.request(sequence);
        self.chart_pane_controller
            .set_pending_target(sequence, interval, Some(instrument.clone()));
        self.chart_state = ChartState::Loading;
        self.clear_chart_failure(cx);
        Self::clear_indicator_failure("series_selection", cx);
        self.series_message.clear();
        cx.notify();
        true
    }
    /// Searches every provider, one provider, or one exchange of a provider. A pending
    /// selection keeps its scope, so its reply still reaches the lane that issued it.
    pub(super) fn choose_symbol_scope(
        &mut self,
        scope: SymbolSearchScope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.market_state.symbol_selection_pending {
            return;
        }
        self.chrome.close_symbol_provider_menu();
        if self.symbol_entry.set_scope(scope) {
            self.chart_chrome.symbol_search_scope = scope;
            Self::emit_chart_chrome_changed(cx);
            self.chrome.set_selection(0);
        }
        // An empty query opens each provider's own listing: its markets, or its
        // products, each of which opens its front month.
        if let Some(input) = self.symbol_entry.input() {
            input.update(cx, |input, input_cx| {
                input.set_value("", window, input_cx);
            });
        }
        self.search_symbol_query("", cx);
        cx.notify();
    }

    pub(super) fn toggle_symbol_provider_menu(&mut self, cx: &mut Context<Self>) {
        self.chrome.toggle_symbol_provider_menu();
        cx.notify();
    }

    /// Shows or hides a provider's exchange and category flyout beside the open scope menu,
    /// the way timeframe groups open their flyouts: hovering a provider row opens its
    /// flyout, other rows close it.
    pub(super) fn set_symbol_scope_flyout(
        &mut self,
        provider: Option<ProviderId>,
        cx: &mut Context<Self>,
    ) {
        if self.chrome.set_symbol_scope_flyout(provider) {
            cx.notify();
        }
    }

    /// Includes or excludes one instrument category from symbol search and re-runs the current
    /// query. The last included category cannot be excluded, so search always returns something.
    pub(super) fn toggle_symbol_search_category(
        &mut self,
        category: SymbolSearchCategory,
        cx: &mut Context<Self>,
    ) {
        let mut categories = self.chart_chrome.symbol_search_categories;
        match category {
            SymbolSearchCategory::Futures => categories.futures = !categories.futures,
            SymbolSearchCategory::Equities => categories.equities = !categories.equities,
        }
        if !categories.futures && !categories.equities {
            return;
        }
        self.chart_chrome.symbol_search_categories = categories;
        Self::emit_chart_chrome_changed(cx);
        self.search_symbol_input(cx);
        cx.notify();
    }

    pub(super) fn instrument_entries(&self, _cx: &App) -> Vec<InstrumentMenuEntry> {
        self.symbol_entry.browser().menu_entries()
    }

    /// Selects an instrument row, or opens a product row's nearest-expiry contract once its
    /// contracts are listed. Reports whether a selection was scheduled or a product is
    /// opening, which is when a chart menu closes.
    pub(super) fn activate_instrument_entry(
        &mut self,
        action: &InstrumentMenuAction,
        target: SymbolSelectionTarget,
        cx: &mut Context<Self>,
    ) -> bool {
        match action {
            InstrumentMenuAction::Select(selection) => {
                self.select_instrument(*selection, target, cx)
            }
            InstrumentMenuAction::OpenProduct(product) => {
                let Some(request) = self.symbol_entry.browser_mut().open_product(product) else {
                    return false;
                };
                self.symbol_entry.begin_product_opening(target);
                let dispatched = self.dispatch_symbol_search(request, cx);
                if !dispatched {
                    self.symbol_entry.cancel_product_opening();
                }
                cx.notify();
                dispatched
            }
            InstrumentMenuAction::Inert => false,
        }
    }

    fn scroll_chrome_selection_into_view(&self, cx: &App) {
        let selection = self.chrome.selection();
        match self.chrome.overlay() {
            Some(ChromeOverlay::Instrument) if self.symbol_entry.browser().has_results() => {
                self.scrolls.instrument.scroll_to_item(selection);
            }
            Some(ChromeOverlay::Indicator) => {
                if let Some(item) = indicator_menu_scroll_item(
                    &self.indicator_menu_entries(cx),
                    self.chart_chrome.indicator_favorites,
                    selection,
                ) {
                    self.scrolls.indicator.scroll_to_item(item);
                }
            }
            Some(ChromeOverlay::TimeZone) if !self.time_zone_matches(cx).is_empty() => {
                self.scrolls.time_zone.scroll_to_item(selection);
            }
            _ => {}
        }
    }

    fn sync_instrument_menu_keyboard(&mut self, cx: &App) {
        if self.chrome.list_keyboard_active() {
            return;
        }
        self.chrome.set_selection(
            current_instrument_menu_index(&self.instrument_entries(cx)).unwrap_or(0),
        );
    }

    pub(super) fn select_instrument(
        &mut self,
        selection: InstrumentMenuSelection,
        target: SymbolSelectionTarget,
        cx: &mut Context<Self>,
    ) -> bool {
        if target == SymbolSelectionTarget::Watchlist && self.market_state.symbol_selection_pending
        {
            return false;
        }
        #[cfg(feature = "diagnostics")]
        let started = Instant::now();
        let selected = (|| {
            let Some(descriptor) = super::provider_presentation(selection.provider()) else {
                return false;
            };
            let Some(selection) = self.symbol_entry.browser_mut().select(selection) else {
                return false;
            };
            let provider = selection.provider.id();
            if target == SymbolSelectionTarget::Chart {
                let request = aeris_desktop::market_worker::CatalogSelectionRequest {
                    sequence: 0,
                    browser_generation: selection.generation.get() as u64,
                    search_generation: selection.search_generation.get() as u64,
                    provider: provider.to_string(),
                    symbol: selection.instrument.symbol.clone(),
                    exchange: selection.instrument.exchange.clone(),
                    entitlement_id: descriptor.selection_entitlement_id.to_string(),
                    interval: self.interval,
                };
                let Ok(sequence) = self.market_worker.try_select_catalog(request) else {
                    self.symbol_entry
                        .browser_mut()
                        .reject_selection(selection.generation);
                    Self::post_symbol_selection_notice(
                        selection.provider,
                        tr!(workspace::MARKET_SELECTION_UNSCHEDULED),
                        cx,
                    );
                    cx.notify();
                    return false;
                };
                self.chart_pane_controller.request(sequence);
                self.symbol_entry.selection_scheduled(target);
                self.market_state.symbol_selection_pending = true;
                cx.notify();
                return true;
            }
            let request = SelectProviderInstrument {
                startup_resolve: false,
                consumer_id: 0,
                selection_generation: selection.generation.get() as u64,
                search_generation: selection.search_generation.get() as u64,
                provider: provider.to_string(),
                symbol: selection.instrument.symbol.clone(),
                exchange: selection.instrument.exchange.clone(),
                entitlement_id: descriptor.selection_entitlement_id.to_string(),
            };
            if self.market_worker.try_select_provider(request).is_err() {
                self.symbol_entry
                    .browser_mut()
                    .reject_selection(selection.generation);
                Self::post_symbol_selection_notice(
                    selection.provider,
                    tr!(workspace::MARKET_SELECTION_UNSCHEDULED),
                    cx,
                );
                cx.notify();
                return false;
            }
            self.symbol_entry.selection_scheduled(target);
            self.market_state.symbol_selection_pending = true;
            cx.notify();
            true
        })();
        #[cfg(feature = "diagnostics")]
        self.foreground_interactions
            .record_instrument_selection(elapsed_nanos(started));
        selected
    }

    pub(super) fn open_chrome_overlay(
        &mut self,
        overlay: ChromeOverlay,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_chrome_overlay_with_trigger(overlay, None, window, cx);
    }

    pub(super) fn open_chrome_overlay_at(
        &mut self,
        overlay: ChromeOverlay,
        trigger_position: gpui::Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_chrome_overlay_with_trigger(overlay, Some(trigger_position), window, cx);
    }

    fn open_chrome_overlay_with_trigger(
        &mut self,
        overlay: ChromeOverlay,
        trigger_position: Option<gpui::Point<Pixels>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.chrome.is_overlay_open(overlay) {
            self.close_chrome_overlay(window, cx);
            return;
        }
        if overlay == ChromeOverlay::Instrument {
            self.symbol_entry.open_for(SymbolSelectionTarget::Chart);
        }
        if matches!(overlay, ChromeOverlay::Instrument | ChromeOverlay::Accounts) {
            // Both surfaces present the broker connections; the runtime check reads the
            // local credential vault in the background and never blocks this frame.
            window.dispatch_action(Box::new(RefreshBrokerConnections), cx);
        }
        self.chrome.open(overlay, trigger_position);
        if overlay != ChromeOverlay::QuickTimeframe {
            self.timeframe_input.update(cx, |input, input_cx| {
                input.set_value("", window, input_cx);
            });
        }
        if overlay == ChromeOverlay::TimeZone {
            self.time_zone_input.update(cx, |input, input_cx| {
                input.set_value("", window, input_cx);
            });
        }
        match overlay {
            ChromeOverlay::Timeframe => self.sync_timeframe_menu_selection(),
            ChromeOverlay::ChartType => self.sync_chart_type_menu_selection(cx),
            ChromeOverlay::QuickTimeframe => self.sync_quick_timeframe_selection(cx),
            ChromeOverlay::Instrument => self.chrome.set_selection(
                current_instrument_menu_index(&self.instrument_entries(cx)).unwrap_or(0),
            ),
            ChromeOverlay::Indicator | ChromeOverlay::Accounts => self.chrome.set_selection(0),
            ChromeOverlay::TimeZone => self.sync_time_zone_menu_selection(cx),
        }
        match overlay {
            ChromeOverlay::Instrument => {
                self.scrolls.instrument.set_offset(point(px(0.0), px(0.0)));
                if let Some(input) = self.symbol_entry.input() {
                    input.update(cx, |input, input_cx| input.focus(window, input_cx));
                }
                self.refresh_instrument_listing(cx);
                self.sync_instrument_menu_keyboard(cx);
            }
            ChromeOverlay::Indicator => {
                self.scrolls.indicator.set_offset(point(px(0.0), px(0.0)));
                self.indicator_input
                    .update(cx, |input, input_cx| input.focus(window, input_cx));
            }
            ChromeOverlay::QuickTimeframe => {
                self.timeframe_input
                    .update(cx, |input, input_cx| input.focus(window, input_cx));
            }
            ChromeOverlay::TimeZone => {
                self.scrolls.time_zone.set_offset(point(px(0.0), px(0.0)));
                self.time_zone_input
                    .update(cx, |input, input_cx| input.focus(window, input_cx));
            }
            ChromeOverlay::Timeframe | ChromeOverlay::ChartType => {
                self.chrome_focus.focus(window, cx);
            }
            ChromeOverlay::Accounts => {
                self.sync_accounts_tab_editors(window, cx);
                self.chrome_focus.focus(window, cx);
            }
        }
        cx.notify();
    }

    pub(super) fn close_chrome_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(overlay) = self.chrome.open_overlay() else {
            return;
        };
        if overlay == ChromeOverlay::Instrument {
            self.chrome.close_symbol_provider_menu();
            self.symbol_entry
                .menu_closed(self.market_state.symbol_selection_pending);
            if let Some(input) = self.symbol_entry.input() {
                input.update(cx, |input, input_cx| {
                    input.set_value("", window, input_cx);
                });
            }
        }
        match overlay {
            ChromeOverlay::Indicator => {
                self.indicator_input.update(cx, |input, input_cx| {
                    input.set_value("", window, input_cx);
                });
            }
            ChromeOverlay::QuickTimeframe => {
                self.chrome.clear_quick_timeframe_error();
                self.timeframe_input.update(cx, |input, input_cx| {
                    input.set_value("", window, input_cx);
                });
            }
            ChromeOverlay::TimeZone => {
                self.time_zone_input.update(cx, |input, input_cx| {
                    input.set_value("", window, input_cx);
                });
            }
            ChromeOverlay::Accounts => {
                // An unfinished form or confirmation never outlives the panel that owns it.
                self.trading_pnl.account_creator = None;
                self.trading_pnl.account_delete_confirmation = None;
                self.trading_pnl.trade_copier = None;
                self.trading_pnl.risk_rules = None;
                window.dispatch_action(Box::new(CancelProviderLogin), cx);
            }
            ChromeOverlay::Instrument | ChromeOverlay::Timeframe | ChromeOverlay::ChartType => {}
        }
        self.chrome_focus.focus(window, cx);
        if cx.reduce_motion() {
            self.chrome.dismiss();
            cx.notify();
            return;
        }

        let closing = self.chrome.begin_close();
        cx.spawn_in(window, async move |app, cx| {
            cx.background_executor()
                .timer(CHROME_OVERLAY_EXIT_DURATION)
                .await;
            if let Err(error) = app.update_in(cx, |app, _, app_cx| {
                if app.chrome.finish_close(closing) {
                    app_cx.notify();
                }
            }) && app.upgrade().is_some()
            {
                diagnostic!("Live pane chrome close could not reach its window: {error}");
            }
        })
        .detach();
        cx.notify();
    }

    /// Whether the surface lets chart shortcuts act: it has a chart and no chrome overlay or
    /// modal is open. Keyboard focus is the workspace's to judge.
    pub(super) fn chart_shortcuts_unblocked(&self) -> bool {
        self.chrome.overlay().is_none()
            && self.trading_pnl.account_creator.is_none()
            && self.trading_pnl.account_delete_confirmation.is_none()
            && self.indicator_settings_dialog.is_none()
            && self.chart.is_some()
    }

    /// Whether keyboard focus rests on this surface itself, its chrome or its chart, rather
    /// than on one of its text fields or on drawing text being edited.
    pub(super) fn holds_keyboard_focus(&self, window: &Window, cx: &App) -> bool {
        self.chrome_focus.is_focused(window)
            || self.chart.as_ref().is_some_and(|chart| {
                let chart = chart.read(cx);
                chart.has_keyboard_focus(window) && !chart.is_editing_text()
            })
    }

    /// Returns keyboard focus to the surface: its chart, or its chrome before a chart exists.
    pub(super) fn focus_keyboard(&self, window: &mut Window, cx: &mut Context<Self>) {
        match self.chart.clone() {
            Some(chart) => chart.update(cx, |chart, cx| chart.focus_keyboard(window, cx)),
            None => self.chrome_focus.focus(window, cx),
        }
    }

    /// Keys while a modal is open: `None` when no modal is, otherwise whether the key was
    /// consumed. Text editing inside a modal owns ordinary key input, so typed characters never
    /// reach the workspace-wide symbol and timeframe typeahead as chart shortcuts.
    fn modal_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<bool> {
        let escape = event.keystroke.key.eq_ignore_ascii_case("escape");
        if self.trading_pnl.account_creator.is_some() {
            if escape {
                self.trading_pnl.account_creator = None;
                cx.notify();
            }
            return Some(escape);
        }
        if self.trading_pnl.account_delete_confirmation.is_some() {
            if escape {
                self.trading_pnl.account_delete_confirmation = None;
                cx.notify();
            }
            return Some(escape);
        }
        if self.indicator_settings_dialog.is_some() {
            let drawing = escape && self.drawing_settings_dialog_open();
            if drawing {
                self.escape_drawing_settings_dialog(window, cx);
            }
            return Some(drawing);
        }
        None
    }

    /// `workspace_focused` says whether keyboard focus rests on the workspace itself rather
    /// than on a text field; only then may a typed key open typeahead.
    pub(super) fn on_terminal_key_down(
        &mut self,
        event: &KeyDownEvent,
        workspace_focused: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some(handled) = self.modal_key_down(event, window, cx) {
            return handled;
        }
        if let Some(command) =
            fullscreen_escape_command(event.keystroke.key.as_str(), window.is_fullscreen())
        {
            command.execute(window);
            return true;
        }
        if self.consume_chrome_typeahead(event, workspace_focused, window, cx) {
            return true;
        }
        let Some(overlay) = self.chrome.open_overlay() else {
            return false;
        };
        let timeframe_menu = overlay == ChromeOverlay::Timeframe;
        match event.keystroke.key.as_str() {
            "escape" => {
                if timeframe_menu && self.chrome.timeframe_flyout().is_some() {
                    self.close_timeframe_flyout(cx);
                } else {
                    self.close_chrome_overlay(window, cx);
                }
            }
            "up" => {
                if timeframe_menu && self.chrome.focus_timeframe_flyout_keyboard() {
                    cx.notify();
                    return true;
                }
                self.chrome.select_previous_row();
                self.scroll_chrome_selection_into_view(cx);
                cx.notify();
            }
            "down" => {
                if timeframe_menu && self.chrome.focus_timeframe_flyout_keyboard() {
                    cx.notify();
                    return true;
                }
                let count = match overlay {
                    ChromeOverlay::Instrument => self.instrument_entries(cx).len(),
                    ChromeOverlay::Indicator => self.indicator_menu_entries(cx).len(),
                    ChromeOverlay::Timeframe => self.timeframe_menu_keyboard_count(),
                    ChromeOverlay::ChartType => super::provider_chart_types(self.provider).len(),
                    ChromeOverlay::QuickTimeframe => self.quick_timeframe_matches(cx).len(),
                    ChromeOverlay::TimeZone => self.time_zone_matches(cx).len(),
                    // The Accounts panel is a form, not a keyboard-navigated list.
                    ChromeOverlay::Accounts => 0,
                };
                self.chrome.select_next_row(count);
                self.scroll_chrome_selection_into_view(cx);
                cx.notify();
            }
            "left" if timeframe_menu => {
                self.close_timeframe_flyout(cx);
            }
            "right" if timeframe_menu => {
                if self.chrome.timeframe_flyout().is_none()
                    && let Some(group) = timeframe_menu_groups(self.available_intervals())
                        .get(self.chrome.selection())
                        .copied()
                {
                    self.open_timeframe_group(group, true, cx);
                }
            }
            "enter" => return self.handle_chrome_enter(window, cx),
            _ => return false,
        }
        true
    }

    fn handle_chrome_enter(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        match self.chrome.overlay() {
            Some(ChromeOverlay::Timeframe) => {
                if let Some(group) = self.chrome.timeframe_flyout() {
                    if self.chrome.focus_timeframe_flyout_keyboard() {
                        cx.notify();
                    } else {
                        let intervals =
                            timeframe_group_intervals(group, self.available_intervals());
                        self.apply_highlighted_interval(&intervals, window, cx);
                    }
                } else if let Some(group) = timeframe_menu_groups(self.available_intervals())
                    .get(self.chrome.selection())
                    .copied()
                {
                    self.open_timeframe_group(group, true, cx);
                }
            }
            Some(ChromeOverlay::ChartType) => self.apply_highlighted_chart_type(window, cx),
            Some(ChromeOverlay::TimeZone | ChromeOverlay::QuickTimeframe) => {
                // InputState emits PressEnter before propagating the raw key.
                // Its subscription owns submission: handling both would submit
                // again after closing clears the query, selecting another interval.
                return false;
            }
            // Accounts form inputs own their own Enter handling.
            Some(
                ChromeOverlay::Instrument | ChromeOverlay::Indicator | ChromeOverlay::Accounts,
            )
            | None => return false,
        }
        true
    }

    fn consume_chrome_typeahead(
        &mut self,
        event: &KeyDownEvent,
        workspace_focused: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if chrome_typeahead_blocked(event) {
            return false;
        }
        if self.chrome.is_overlay_closing() {
            return false;
        }
        if self.drawing_toolbar_state(cx).active_tool == Some(ChartDrawingKind::Text) {
            return false;
        }
        if self
            .chart
            .as_ref()
            .is_some_and(|chart| chart.read(cx).is_editing_text())
        {
            return false;
        }
        let Some(typed) = chrome_typeahead_char(event) else {
            return false;
        };
        // A key typed into a text field outside the workspace's own focus (order quantity,
        // ticket ticks) belongs to that field and must never open typeahead.
        if self.chrome.overlay().is_none() && (event.is_held || !workspace_focused) {
            return false;
        }
        match self.chrome.overlay() {
            None if typed.is_ascii_digit() => {
                self.begin_quick_timeframe(typed, window, cx);
                true
            }
            None if typed.is_ascii_alphabetic() => self.begin_symbol_typeahead(typed, window, cx),
            Some(
                ChromeOverlay::Instrument
                | ChromeOverlay::Indicator
                | ChromeOverlay::Timeframe
                | ChromeOverlay::QuickTimeframe
                | ChromeOverlay::ChartType
                | ChromeOverlay::TimeZone
                | ChromeOverlay::Accounts,
            )
            | None => false,
        }
    }

    fn begin_quick_timeframe(&mut self, typed: char, window: &mut Window, cx: &mut Context<Self>) {
        self.timeframe_input.update(cx, |input, input_cx| {
            input.set_value(typed.to_string(), window, input_cx);
            input.focus(window, input_cx);
        });
        self.open_chrome_overlay(ChromeOverlay::QuickTimeframe, window, cx);
    }

    fn begin_symbol_typeahead(
        &mut self,
        typed: char,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(input) = self.symbol_entry.input().cloned() else {
            return false;
        };
        let query = typed.to_string();
        input.update(cx, |input, input_cx| {
            input.set_value(&query, window, input_cx);
            input.focus(window, input_cx);
        });
        self.search_symbol_query(&query, cx);
        self.open_chrome_overlay(ChromeOverlay::Instrument, window, cx);
        true
    }

    #[cfg(feature = "diagnostics")]
    fn record_live_evidence_publication(&mut self, update: &ReplayStreamUpdate) {
        if !self.live_evidence_enabled || self.live_evidence_publications >= 256 {
            return;
        }
        self.live_evidence_publications = self.live_evidence_publications.saturating_add(1);
        match update {
            ReplayStreamUpdate::Snapshot(snapshot) => {
                let interval_nanos = (snapshot.bar_definition().interval_seconds > 0).then(|| {
                    i64::from(snapshot.bar_definition().interval_seconds)
                        .saturating_mul(1_000_000_000)
                });
                let gap_evidence = interval_nanos.map(|interval_nanos| {
                    snapshot_gaps(
                        snapshot
                            .bars()
                            .iter()
                            .map(|bar| bar.provenance().exchange_timestamp_unix_nanos),
                        interval_nanos,
                    )
                });
                let first_timestamp = snapshot
                    .bars()
                    .first()
                    .map_or(0, |bar| bar.provenance().exchange_timestamp_unix_nanos);
                let last_timestamp = snapshot
                    .bars()
                    .last()
                    .map_or(0, |bar| bar.provenance().exchange_timestamp_unix_nanos);
                let interior_gaps = gap_evidence
                    .as_ref()
                    .map_or_else(|| "null".to_string(), |(count, _, _)| count.to_string());
                let gaps = gap_evidence.as_ref().map_or_else(
                    || "[]".to_string(),
                    |(_, gaps, _)| serde_json::json!(gaps).to_string(),
                );
                let gaps_truncated = gap_evidence
                    .as_ref()
                    .is_some_and(|(_, _, truncated)| *truncated);
                let interval_nanos =
                    interval_nanos.map_or_else(|| "null".to_string(), |value| value.to_string());
                diagnostic!(
                    "AERIS_LIVE_SNAPSHOT {{\"bar_count\":{},\"first_timestamp\":{first_timestamp},\"last_timestamp\":{last_timestamp},\"interior_gaps\":{interior_gaps},\"interval_nanos\":{interval_nanos},\"gaps\":{gaps},\"gaps_truncated\":{gaps_truncated}}}",
                    snapshot.bars().len()
                );
            }
            ReplayStreamUpdate::Delta(delta) => diagnostic!(
                "AERIS_LIVE_UPDATE {{\"kind\":\"delta\",\"timestamp\":{}}}",
                delta.item().provenance().exchange_timestamp_unix_nanos
            ),
            ReplayStreamUpdate::Tail(tail) => diagnostic!(
                "AERIS_LIVE_UPDATE {{\"kind\":\"tail\",\"timestamp\":{},\"forming\":{}}}",
                tail.item().provenance().exchange_timestamp_unix_nanos,
                tail.forming()
            ),
        }
    }

    /// Replaces the chart with one built from a covering snapshot and every retained surface
    /// state, before it is first drawn.
    pub(super) fn install_snapshot_chart(
        &mut self,
        snapshot: &aeris_application::ReplaySnapshot,
        cx: &mut Context<Self>,
    ) {
        let theme = self.theme;
        let chart = cx.new(move |_| AerisChartView::with_replay_and_theme(snapshot, theme));
        if let Some(name) = &self.provider_display_name {
            chart.update(cx, |chart, _| {
                chart.set_provider_display_name(name, snapshot);
            });
        }
        self.apply_chart_chrome_to_chart(&chart, cx);
        // A replay continues on the replacing chart at the same moment, as across a
        // timeframe or symbol switch.
        let carried_replay = self.carry_bar_replay(cx);
        // An open settings session previews unconfirmed edits; restore the drawing before
        // its state is carried into the new chart.
        self.close_drawing_settings_dialog(false, cx);
        self.capture_outgoing_drawings(cx);
        // The layout's drawings of the new instrument are imported by the next drawing sync,
        // which runs before the chart is first drawn.
        self.retained_chart_presentation
            .drawings
            .begin_chart(self.product.as_ref());
        let mut restore_failed = if let Some(restored) = self.persistence.take_saved_chart() {
            self.retained_chart_presentation.rejected_saved =
                RejectedSavedPresentation::of(&restored);
            self.pane_presentation(Some(&restored)).apply(&chart, cx)
        } else if let Some(state) = &self.retained_chart_presentation.chart_state {
            self.pane_presentation(Some(state)).apply(&chart, cx)
        } else {
            self.apply_retained_indicators_to_chart(&chart, cx);
            self.pane_presentation(None).apply(&chart, cx)
        };
        // WorkspaceChromeState owns indicator name, value, and price-line visibility globally;
        // re-apply after pane price-axis restoration so stale per-pane flags never clobber them.
        chart.update(cx, |chart, _| {
            chart.apply_indicator_chrome_preferences(
                self.chart_chrome.indicator_name_labels_visible,
                self.chart_chrome.indicator_value_labels_visible,
                self.chart_chrome.indicator_price_lines_visible,
            );
        });
        restore_failed |= self.retained_chart_presentation.rejected_saved.any();
        if restore_failed {
            Self::post_chart_restore_failure(cx);
        } else {
            Self::clear_indicator_failure("chart_restore", cx);
        }
        self.apply_market_session_to_chart(&chart, cx);
        self.install_trading_session_calendar(&chart, cx);
        self.apply_provider_trade_prints(&chart, cx);
        replace_chart_price_alert_lines(
            Some(&chart),
            self.alerts.alerts(),
            self.product.as_ref(),
            cx,
        );
        if let Some((start, end)) = self.persistence.restored_viewport() {
            chart.update(cx, |chart, _| {
                chart.set_visible_time_range_unix_nanos(start, end);
            });
        }
        self.persistence
            .adopt_chart_user_state(chart.read(cx).user_state_revision());
        self.observed_chart = ObservedChart {
            clock_revision: chart.read(cx).clock_revision(),
            selected_drawing: chart.read(cx).selected_drawing_id(),
        };
        self.retained_chart_presentation
            .drawings
            .settle_chart(chart.read(cx));
        observe_chart(Some(&chart), cx);
        self.chart = Some(chart);
        // The new chart has no trading layer yet. Forgetting the applied selection makes the
        // pane's next observation project the current orders and position onto it, instead of
        // leaving them off the chart until an unrelated trading publication arrives.
        self.trading_pnl.applied_selection = None;
        cx.notify();
        self.chart_pane_controller.chart_installed();
        self.sync_order_book_demand(cx);
        // Interval switches keep the instrument's tape; project it into the new chart now
        // instead of leaving the footprint empty until the next tape revision.
        if self.order_flow.tape().is_some() {
            self.apply_trade_tape_to_chart(TapeApply::Reset, cx);
        }
        self.apply_order_book_to_chart(cx);
        self.sync_open_interest(cx);
        self.sync_liquidations(cx);
        self.synchronize_runtime_studies(cx);
        self.replay_retained_studies_to_chart(cx);
        self.resume_carried_bar_replay(carried_replay, cx);
    }

    /// A provider without trade prints has nothing to draw a footprint or tape study from,
    /// so a restored or retained chart shows candles and no tape panes instead of blank ones.
    fn apply_provider_trade_prints(&self, chart: &Entity<AerisChartView>, cx: &mut Context<Self>) {
        if super::provider_trades_available(self.provider) {
            return;
        }
        chart.update(cx, |chart, _| {
            if chart.chart_type() == ChartType::Footprint {
                chart.set_chart_type(ChartType::Candles);
            }
            let settings = chart.order_flow_settings();
            let without_tape = OrderFlowSettings {
                show_cumulative_delta: false,
                show_delta_histogram: false,
                big_trades: None,
                ..settings
            };
            if without_tape != settings
                && let Err(error) = chart.set_order_flow_settings(without_tape)
            {
                diagnostic!("Aeris tape studies could not be removed: {error}");
            }
        });
    }

    pub(super) fn apply_publication(
        &mut self,
        publication: MarketWorkerPublication,
        cx: &mut Context<Self>,
    ) {
        if !self
            .chart_pane_controller
            .accept_publication(publication.generation.selection_generation())
        {
            return;
        }
        #[cfg(feature = "diagnostics")]
        self.record_live_evidence_publication(&publication.update);
        let MarketWorkerPublication {
            update,
            generation,
            subscription_id,
            worker_label,
            ui_diagnostics,
        } = publication;
        if let (Some(chart), ReplayStreamUpdate::Snapshot(snapshot), Some(name)) =
            (&self.chart, &update, &self.provider_display_name)
        {
            chart.update(cx, |chart, _| {
                chart.set_provider_display_name(name, snapshot);
            });
        }
        self.worker_label = worker_label;
        self.subscription_id = subscription_id;
        self.replay_label =
            generation_status(&self.worker_label, &self.subscription_id, generation);
        // A switch that has been committed but not yet drawn keeps the previous
        // chart on screen. That chart belongs to the previous series, so the
        // replacement's incremental updates must not reach it; only its covering
        // snapshot may, and that snapshot is what swaps the chart.
        let swapping = self.chart_pane_controller.chart_needs_replacement();
        let next_state = match (&self.chart, update) {
            (existing, aeris_application::ReplayStreamUpdate::Snapshot(snapshot))
                if existing.is_none() || swapping =>
            {
                self.install_snapshot_chart(&snapshot, cx);
                // A restored or carried TPO chart saved on another timeframe loads its period.
                self.sync_tpo_interval(cx);
                ChartState::Ready
            }
            (Some(_), _) if swapping => {
                // The replacement has not arrived yet; the previous chart stays
                // as it is rather than being fed another series' bars.
                return;
            }
            (Some(chart), update) => {
                let (accepted, recovery_pending) = chart.update(cx, |chart, _| {
                    let accepted = chart.try_queue_replay_update(update).is_ok();
                    if !accepted {
                        diagnostic!(
                            "chart rejected a market update; canonical resnapshot required"
                        );
                    }
                    (accepted, chart.replay_bridge_metrics().recovery_pending)
                });
                publication_chart_state(accepted, recovery_pending)
            }
            (None, _) => {
                self.reject_incremental_publication(ui_diagnostics, cx);
                return;
            }
        };
        if let Some(diagnostics) = ui_diagnostics {
            #[cfg(feature = "diagnostics")]
            self.hold_ui_diagnostics(diagnostics);
            // Builds without the feature measure no frames, so the diagnostics are
            // released unmeasured.
            #[cfg(not(feature = "diagnostics"))]
            self.market_worker
                .send_ui_diagnostics(UiDiagnosticsFeedback::Coalesced {
                    generation: diagnostics.generation(),
                });
        }
        // A publication says bars arrived, not that they are current. The engine
        // reports readiness separately, and while it is still loading current
        // coverage the chart is showing retained history — promoting it here is
        // what presented a stale chart as ready for the seconds before the
        // provider page and the live handoff landed.
        if next_state == ChartState::Ready && self.chart_state.awaits_engine_readiness() {
            cx.notify();
        } else if next_state == ChartState::Ready {
            self.chart_state = ChartState::Ready;
            self.clear_chart_failure(cx);
            if super::provider_presentation(self.provider).is_some() {
                self.market_state.symbol_selection_pending = false;
                if !self.chart_pane_controller.chart_needs_replacement() {
                    self.chart_pane_controller.finish_replacement();
                }
            }
        } else {
            self.set_chart_state(
                ChartState::Recovering,
                "chart update requires a correlated covering snapshot".to_string(),
                cx,
            );
        }
    }

    fn apply_runtime_series_publication(
        &mut self,
        event: aeris_market_runtime::MarketConsumerEvent,
        received_unix_nanos: i64,
        cx: &mut Context<Self>,
    ) {
        use aeris_market_runtime::MarketRuntimeEvent;
        let (generation, provider, update) = match event.value {
            MarketRuntimeEvent::SeriesSnapshot(snapshot) => {
                let generation = snapshot.generation.0.get();
                if !self.chart_pane_controller.accept_publication(generation) {
                    return;
                }
                let Some(descriptor) = self.descriptor.as_ref() else {
                    return;
                };
                let provider = snapshot.snapshot.series.provider_id.clone();
                let replay = engine_market_worker::replay_runtime_snapshot(
                    &snapshot,
                    descriptor,
                    received_unix_nanos,
                )
                .map(ReplayStreamUpdate::Snapshot);
                (generation, provider, replay)
            }
            MarketRuntimeEvent::SeriesUpdate(tail) => {
                let generation = tail.generation.0.get();
                if !self.chart_pane_controller.accept_publication(generation) {
                    return;
                }
                let provider = tail.series.provider_id.clone();
                let replay =
                    engine_market_worker::replay_runtime_tail_update(&tail, received_unix_nanos)
                        .map(ReplayStreamUpdate::Tail);
                (generation, provider, replay)
            }
            _ => {
                diagnostic!("Aeris pane received an unexpected runtime bar event");
                return;
            }
        };
        let update = match update {
            Ok(update) => update,
            Err(error) => {
                self.set_chart_state(ChartState::Error, error, cx);
                return;
            }
        };
        let evidence = match &update {
            ReplayStreamUpdate::Snapshot(snapshot) => {
                MarketPublicationGeneration::from_snapshot(snapshot)
            }
            ReplayStreamUpdate::Tail(tail) => {
                let sequence = tail.item().value().source_sequence;
                MarketPublicationGeneration::from_tail(
                    tail.publication_generation(),
                    0,
                    sequence,
                    sequence,
                )
            }
            ReplayStreamUpdate::Delta(_) => unreachable!("runtime publishes snapshots or tails"),
        };
        let (subscription_id, worker_label) = engine_market_worker::runtime_presentation(&provider);
        self.apply_publication(
            MarketWorkerPublication {
                update,
                generation: evidence.with_selection_generation(generation),
                subscription_id,
                worker_label,
                ui_diagnostics: None,
            },
            cx,
        );
    }

    /// Holds a publication's diagnostics until the frame that presents it; a newer
    /// publication coalesces the held one.
    #[cfg(feature = "diagnostics")]
    fn hold_ui_diagnostics(&mut self, diagnostics: PendingUiDiagnostics) {
        if let Some(replaced) = self.pending_ui_diagnostics.replace(diagnostics) {
            self.market_worker
                .send_ui_diagnostics(UiDiagnosticsFeedback::Coalesced {
                    generation: replaced.generation(),
                });
        }
    }

    #[cfg(feature = "diagnostics")]
    pub(super) const fn take_ui_diagnostics(&mut self) -> Option<PendingUiDiagnostics> {
        self.pending_ui_diagnostics.take()
    }

    fn reject_incremental_publication(
        &mut self,
        diagnostics: Option<PendingUiDiagnostics>,
        cx: &mut Context<Self>,
    ) {
        if let Some(diagnostics) = diagnostics {
            self.market_worker
                .send_ui_diagnostics(UiDiagnosticsFeedback::Coalesced {
                    generation: diagnostics.generation(),
                });
        }
        self.set_chart_state(
            ChartState::Error,
            "market update arrived before the initial covering snapshot".to_string(),
            cx,
        );
    }

    fn apply_recovery_message(
        &mut self,
        generation: u64,
        request_id: u64,
        failure: MarketRecoveryFailure,
        cx: &mut Context<Self>,
    ) {
        // A recovery result is a lifecycle outcome, not an incremental bar.
        // The still-displayed series cannot settle a replacement request.
        if self.chart_pane_controller.accept_series_state(generation) {
            self.apply_recovery(request_id, Err(failure), cx);
        }
    }

    fn apply_runtime_recovery(
        &mut self,
        event: aeris_market_runtime::MarketConsumerEvent,
        request_id: u64,
        received_unix_nanos: i64,
        cx: &mut Context<Self>,
    ) {
        let aeris_market_runtime::MarketRuntimeEvent::SeriesSnapshot(snapshot) = event.value else {
            diagnostic!("Aeris pane received an unexpected recovery event");
            return;
        };
        let generation = snapshot.generation.0.get();
        if !self.chart_pane_controller.accept_series_state(generation)
            || self
                .product
                .as_ref()
                .is_none_or(|product| product.provider != snapshot.snapshot.series.provider_id)
        {
            return;
        }
        let Some(descriptor) = self.descriptor.as_ref() else {
            return;
        };
        let replay = match engine_market_worker::replay_runtime_snapshot(
            &snapshot,
            descriptor,
            received_unix_nanos,
        ) {
            Ok(replay) => replay,
            Err(error) => {
                self.apply_recovery(request_id, Err(MarketRecoveryFailure::Failed(error)), cx);
                return;
            }
        };
        let (subscription_id, worker_label) =
            engine_market_worker::runtime_presentation(&snapshot.snapshot.series.provider_id);
        self.apply_recovery(
            request_id,
            Ok(Box::new(MarketWorkerBootstrap {
                generation: MarketPublicationGeneration::from_snapshot(&replay)
                    .with_selection_generation(generation),
                snapshot: replay,
                subscription_id,
                worker_label,
            })),
            cx,
        );
    }

    fn apply_recovery(
        &mut self,
        request_id: u64,
        result: Result<Box<MarketWorkerBootstrap>, MarketRecoveryFailure>,
        cx: &mut Context<Self>,
    ) {
        let bootstrap = match result {
            Ok(bootstrap) => bootstrap,
            // The replacement request or selection delivers its own covering snapshot, which
            // replaces this chart; retrying or reporting the retired request would be wrong.
            Err(MarketRecoveryFailure::Superseded) => return,
            Err(MarketRecoveryFailure::Failed(error)) => {
                let current = self.chart.as_ref().is_some_and(|chart| {
                    chart.update(cx, |chart, chart_cx| {
                        let current = chart.mark_replay_recovery_failed(request_id);
                        if current {
                            chart_cx.notify();
                        }
                        current
                    })
                });
                if !current {
                    return;
                }
                self.apply_market_state_message(ChartState::Error, error.clone(), cx);
                diagnostic!("fixture recovery {request_id} failed: {error}");
                return;
            }
        };
        let Some(chart) = &self.chart else {
            self.set_chart_state(
                ChartState::Error,
                "recovery response arrived before the initial snapshot".to_string(),
                cx,
            );
            return;
        };
        let install = chart.update(cx, |chart, chart_cx| {
            let installed = chart.install_replay_recovery(request_id, &bootstrap.snapshot);
            chart_cx.notify();
            installed
        });
        match install {
            Ok(true) => {
                self.replay_label = generation_status(
                    &self.worker_label,
                    &bootstrap.subscription_id,
                    bootstrap.generation,
                );
                self.apply_market_state_message(
                    ChartState::Ready,
                    "market snapshot is current".to_string(),
                    cx,
                );
            }
            Ok(false) => {
                let metrics = chart.read(cx).replay_bridge_metrics();
                if metrics.snapshot_required && !metrics.recovery_pending {
                    self.apply_market_state_message(
                        ChartState::Error,
                        "chart recovery exhausted its snapshot retry budget".to_string(),
                        cx,
                    );
                }
            }
            Err(error) => {
                chart.update(cx, |chart, chart_cx| {
                    chart.mark_replay_recovery_failed(request_id);
                    chart_cx.notify();
                });
                self.apply_market_state_message(ChartState::Error, error.to_string(), cx);
                diagnostic!("fixture recovery {request_id} was rejected: {error}");
            }
        }
    }

    fn mark_market_stream_invalid(&mut self, cx: &mut Context<Self>) {
        if let Some(chart) = &self.chart {
            chart.update(cx, |chart, chart_cx| {
                chart.mark_replay_stream_invalid();
                chart_cx.notify();
            });
        }
        diagnostic!("market worker invalidated the stream");
    }

    /// Reports whether a selection handoff must keep the chart covered.
    ///
    /// Until the replacement's covering snapshot and its readiness have both
    /// arrived, the pixels belong to the series the trader just left, whether
    /// the instrument or only the interval changed. Showing them uncovered
    /// presents the old series as the new selection and then pops the
    /// replacement in without any loading state.
    pub(super) fn showing_superseded_series(&self) -> bool {
        super::provider_presentation(self.provider).is_some()
            && self.chart.is_some()
            && (self.chart_pane_controller.has_pending_selection()
                || self.chart_pane_controller.chart_needs_replacement()
                || (self.chart_pane_controller.has_restore_target()
                    && self.chart_state != ChartState::Ready))
    }

    fn set_chart_state(&mut self, state: ChartState, _message: String, cx: &mut Context<Self>) {
        if matches!(state, ChartState::Stale | ChartState::Recovering) {
            self.mark_market_stream_invalid(cx);
        }
        if state == ChartState::Error {
            self.chart_failure = Some(ChartFailure::Market);
            Self::post_chart_failure(ChartFailure::Market, cx);
        } else if matches!(
            state,
            ChartState::Ready | ChartState::AwaitingData | ChartState::HistoryUnavailable
        ) {
            self.clear_chart_failure(cx);
            Self::clear_indicator_failure("series_selection", cx);
        }
        self.chart_state = state;
        cx.notify();
    }

    fn post_chart_failure(failure: ChartFailure, cx: &mut Context<Self>) {
        Self::post_indicator_failure(
            "chart_state",
            tr!(workspace::CHART_UNAVAILABLE),
            failure.detail(),
            cx,
        );
    }

    fn clear_chart_failure(&mut self, cx: &mut Context<Self>) {
        self.chart_failure = None;
        Self::clear_indicator_failure("chart_state", cx);
    }

    pub(super) fn emit_initial_chart_failure_notice(&mut self, cx: &mut Context<Self>) {
        if let Some(failure) = self.chart_failure {
            Self::post_chart_failure(failure, cx);
        }
    }

    fn dispatch_recovery(&mut self, cx: &mut Context<Self>) {
        if !self.market_worker.is_connected() {
            return;
        }
        let Some(chart) = &self.chart else {
            return;
        };
        let worker = &self.market_worker;
        let dispatch = chart.update(cx, |chart, chart_cx| {
            let result =
                chart.try_dispatch_replay_recovery(|command| worker.try_send_recovery(command));
            if result.as_ref().is_ok_and(|dispatched| *dispatched) {
                chart_cx.notify();
            }
            result
        });
        match dispatch {
            Ok(_) | Err(TrySendError::Full(_)) => {}
            Err(TrySendError::Disconnected(command)) => {
                self.market_worker.mark_disconnected();
                chart.update(cx, |chart, chart_cx| {
                    chart.mark_replay_recovery_failed(command.request_id);
                    chart_cx.notify();
                });
            }
        }
    }

    fn apply_market_worker_message(
        &mut self,
        message: PaneProjectionEvent,
        cx: &mut Context<Self>,
    ) {
        match message {
            PaneProjectionEvent::RuntimeProjection(projection) => {
                if let Some(received_unix_nanos) = projection.received_unix_nanos {
                    if let Some(request_id) = projection.recovery_request_id {
                        self.apply_runtime_recovery(
                            projection.event,
                            request_id,
                            received_unix_nanos,
                            cx,
                        );
                    } else {
                        self.apply_runtime_series_publication(
                            projection.event,
                            received_unix_nanos,
                            cx,
                        );
                    }
                } else {
                    self.apply_fenced_runtime_event(
                        projection.event,
                        projection.selection_generation,
                        cx,
                    );
                }
            }
            PaneProjectionEvent::LocalFailure { scope, message } => {
                self.apply_local_failure(scope, message, cx);
            }
            PaneProjectionEvent::SessionStatus { generation, status } => match status {
                aeris_desktop::market_worker::LocalSessionStatus::Connection {
                    state,
                    transport_rtt_nanos,
                } => {
                    self.apply_market_connection_message(
                        generation,
                        state,
                        transport_rtt_nanos,
                        cx,
                    );
                }
                aeris_desktop::market_worker::LocalSessionStatus::MarketSession(status) => {
                    self.apply_fenced_market_session_status(generation, status, cx);
                }
            },
            PaneProjectionEvent::LocalCommandOutcome(outcome) => {
                self.apply_local_command_outcome(outcome, cx);
            }
        }
    }

    pub(super) fn apply_local_command_outcome(
        &mut self,
        outcome: aeris_desktop::market_worker::LocalCommandOutcome,
        cx: &mut Context<Self>,
    ) {
        use aeris_desktop::market_worker::LocalCommandOutcome;
        match outcome {
            LocalCommandOutcome::DefaultUnavailable { generation } => {
                if self.product.is_none()
                    && self
                        .chart_pane_controller
                        .accept_initial_instrument(generation)
                {
                    self.chart_failure = Some(ChartFailure::NoDefault);
                    self.chart_state = ChartState::Error;
                    cx.notify();
                }
            }
            LocalCommandOutcome::BoundDescriptor {
                generation,
                descriptor,
                provider_display_name,
            } => {
                if self.chart_pane_controller.is_pending(generation)
                    || self
                        .chart_pane_controller
                        .accept_initial_instrument(generation)
                {
                    self.pending_descriptor = Some((generation, *descriptor));
                    self.pending_provider_display_name = Some((generation, provider_display_name));
                }
            }
            LocalCommandOutcome::EngineSelection {
                sequence,
                succeeded,
            } => {
                if succeeded {
                    self.commit_pending_selection(sequence, cx);
                } else {
                    self.reject_pending_engine_selection(sequence, cx);
                }
            }
            LocalCommandOutcome::CatalogSwitch {
                sequence,
                browser_generation,
                result,
            } => match result {
                Ok((instrument, interval)) => {
                    self.apply_catalog_switch(
                        sequence,
                        browser_generation,
                        instrument,
                        interval,
                        cx,
                    );
                }
                Err(_) => self.reject_catalog_switch(sequence, browser_generation, cx),
            },
            LocalCommandOutcome::SelectedInstrument {
                generation,
                instrument,
            } => self.apply_selected_instrument(generation, instrument),
            LocalCommandOutcome::Recovery {
                generation,
                request_id,
                failure,
            } => self.apply_recovery_message(generation, request_id, failure, cx),
            LocalCommandOutcome::PriceAlertSync {
                sequence,
                succeeded,
            } => self.apply_current_price_alert_sync(sequence, succeeded, cx),
            LocalCommandOutcome::StudyRegistration {
                request_sequence,
                result,
            } => match result {
                Ok(study_id) => self.apply_study_registered(request_sequence, study_id, cx),
                Err(message) => {
                    self.apply_study_registration_failed(request_sequence, &message, cx);
                }
            },
            LocalCommandOutcome::StudyReinitialization { study_id, result } => {
                if result.is_ok() {
                    self.apply_study_reinitialized(study_id, cx);
                } else {
                    self.apply_study_reinitialization_failure(study_id, cx);
                }
            }
            LocalCommandOutcome::StudyRemovalFailed { study_id } => {
                self.apply_study_removal_failure(study_id, cx);
            }
        }
    }

    fn apply_local_failure(
        &mut self,
        scope: aeris_desktop::market_worker::LocalFailureScope,
        message: String,
        cx: &mut Context<Self>,
    ) {
        match scope {
            aeris_desktop::market_worker::LocalFailureScope::Catalog => {
                Self::post_symbol_search_notice(tr!(workspace::CATALOG_UNAVAILABLE), cx);
            }
            aeris_desktop::market_worker::LocalFailureScope::Selection(generation) => {
                self.apply_series_state_message(generation, ChartState::Error, message, cx);
            }
        }
    }

    fn apply_fenced_runtime_event(
        &mut self,
        event: aeris_market_runtime::MarketConsumerEvent,
        selection_generation: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        if selection_generation.is_some()
            && !matches!(
                &event.value,
                aeris_market_runtime::MarketRuntimeEvent::ProviderState(_)
            )
        {
            diagnostic!("Aeris pane received unexpected selection-stamped runtime event");
            return;
        }
        match &event.value {
            aeris_market_runtime::MarketRuntimeEvent::ProviderState(_) => {
                if let Some(generation) = selection_generation {
                    self.apply_runtime_provider_state(event, generation, cx);
                } else {
                    diagnostic!("Aeris pane received provider state without a selection fence");
                }
            }
            aeris_market_runtime::MarketRuntimeEvent::SeriesState(_)
            | aeris_market_runtime::MarketRuntimeEvent::DemandError(_) => {
                self.apply_runtime_series_status(event, cx);
            }
            aeris_market_runtime::MarketRuntimeEvent::OrderBookSnapshot(_) => {
                self.apply_runtime_order_book(event, cx);
            }
            aeris_market_runtime::MarketRuntimeEvent::TradeTapeUpdate(_) => {
                self.apply_runtime_trade_tape(event, cx);
            }
            aeris_market_runtime::MarketRuntimeEvent::StudyOutputSnapshot(_)
            | aeris_market_runtime::MarketRuntimeEvent::StudyOutputsInvalidated(_)
            | aeris_market_runtime::MarketRuntimeEvent::StudyRemoved(_)
            | aeris_market_runtime::MarketRuntimeEvent::StudyStyleOverlay(_)
            | aeris_market_runtime::MarketRuntimeEvent::StudySceneDelta(_)
            | aeris_market_runtime::MarketRuntimeEvent::StudyAlertTriggered(_) => {
                self.apply_runtime_study(event, cx);
            }
            aeris_market_runtime::MarketRuntimeEvent::PriceAlertTriggered(_) => {
                self.apply_runtime_price_alert(event, cx);
            }
            aeris_market_runtime::MarketRuntimeEvent::CatalogReady { .. }
            | aeris_market_runtime::MarketRuntimeEvent::ProviderInstrumentSearchResult(_)
            | aeris_market_runtime::MarketRuntimeEvent::ProviderInstrumentSelection(_)
            | aeris_market_runtime::MarketRuntimeEvent::ProviderCatalogRejected { .. }
            | aeris_market_runtime::MarketRuntimeEvent::ProviderMarketScreen(_)
            | aeris_market_runtime::MarketRuntimeEvent::ProviderMarketScreenRejected(_)
            | aeris_market_runtime::MarketRuntimeEvent::ProviderMarketScan(_)
            | aeris_market_runtime::MarketRuntimeEvent::ProviderMarketScanRejected(_) => {
                self.apply_runtime_catalog_event(event, cx);
            }
            _ => diagnostic!("Aeris pane received an unexpected fenced runtime event"),
        }
    }

    fn apply_fenced_market_session_status(
        &mut self,
        generation: u64,
        status: aeris_market_runtime::MarketSessionStatus,
        cx: &mut Context<Self>,
    ) {
        if self.chart_pane_controller.accept_publication(generation) {
            self.apply_market_session_status(status, cx);
        }
    }

    fn apply_runtime_price_alert(
        &mut self,
        event: aeris_market_runtime::MarketConsumerEvent,
        cx: &mut Context<Self>,
    ) {
        if let aeris_market_runtime::MarketRuntimeEvent::PriceAlertTriggered(trigger) = event.value
        {
            self.apply_price_alert_trigger(&trigger, cx);
        } else {
            diagnostic!("Aeris pane received an unexpected runtime price-alert event");
        }
    }

    fn apply_selected_instrument(
        &mut self,
        generation: u64,
        instrument: InstallProviderInstrument,
    ) {
        if self.product.as_ref().is_none_or(|product| {
            product.provider == instrument.provider
                && product.instrument_id == instrument.instrument_id
        }) && self
            .chart_pane_controller
            .adopt_initial_instrument(generation)
        {
            self.provider =
                ProviderId::find(&instrument.provider).unwrap_or_else(ProviderId::unsupported);
            self.product = Some(instrument);
            if self
                .pending_descriptor
                .as_ref()
                .is_some_and(|(bound, _)| *bound == generation)
            {
                self.descriptor = self
                    .pending_descriptor
                    .take()
                    .map(|(_, descriptor)| descriptor);
                self.provider_display_name = self
                    .pending_provider_display_name
                    .take()
                    .map(|(_, name)| name);
            }
            self.persistence.mark_dirty();
        }
    }

    fn apply_market_session_status(
        &mut self,
        status: aeris_market_runtime::MarketSessionStatus,
        cx: &mut Context<Self>,
    ) {
        // Catalog selection can announce the next instrument before its series
        // selection commits. Do not show that session under the previous chart.
        if self
            .product
            .as_ref()
            .is_none_or(|product| product.instrument_id != status.instrument_id)
        {
            return;
        }
        self.market_session_status = Some(status);
        if let Some(chart) = self.chart.clone() {
            self.apply_market_session_to_chart(&chart, cx);
        }
        cx.notify();
    }

    fn apply_market_session_to_chart(
        &self,
        chart: &Entity<AerisChartView>,
        cx: &mut Context<Self>,
    ) {
        let trading =
            chart_market_trading(self.market_session_status.as_ref(), self.product.as_ref());
        chart.update(cx, |chart, chart_cx| {
            chart.set_market_trading(trading);
            chart_cx.notify();
        });
    }

    /// Session profiles follow the trading days of the chart's instrument; its verified terms
    /// can bring the contract hours the calendar is projected from.
    fn install_trading_session_calendar(
        &self,
        chart: &Entity<AerisChartView>,
        cx: &mut Context<Self>,
    ) {
        let calendar = chart_trading_calendar(self.product.as_ref());
        chart.update(cx, |chart, chart_cx| {
            chart.set_trading_session_calendar(calendar);
            chart_cx.notify();
        });
    }

    fn apply_trade_tape(
        &mut self,
        update: &aeris_market_runtime::MarketTradeTapeUpdate,
        cx: &mut Context<Self>,
    ) {
        if !self
            .chart_pane_controller
            .accept_publication(update.generation.0.get())
        {
            return;
        }
        let is_current = self.product.as_ref().is_none_or(|product| {
            update.provider_id == product.provider
                && update.instrument_id == product.instrument_id
                && update.entitlement_id == product.entitlement_id
        });
        if !is_current {
            return;
        }
        match self.order_flow.apply_tape_update(update) {
            TapeApply::Stale => {}
            TapeApply::Broken => {
                diagnostic!(
                    "Aeris pane tape stream broke continuity; the next covering reset restores it"
                );
            }
            apply => {
                self.apply_trade_tape_to_chart(apply, cx);
                cx.notify();
            }
        }
    }

    fn apply_runtime_trade_tape(
        &mut self,
        event: aeris_market_runtime::MarketConsumerEvent,
        cx: &mut Context<Self>,
    ) {
        if let aeris_market_runtime::MarketRuntimeEvent::TradeTapeUpdate(update) = event.value {
            self.apply_trade_tape(&update, cx);
        } else {
            diagnostic!("Aeris pane received an unexpected runtime trade-tape event");
        }
    }

    #[allow(clippy::too_many_lines)]
    fn apply_runtime_study(
        &mut self,
        event: aeris_market_runtime::MarketConsumerEvent,
        cx: &mut Context<Self>,
    ) {
        match event.value {
            aeris_market_runtime::MarketRuntimeEvent::StudyOutputSnapshot(snapshot) => {
                self.apply_study_output_message(&snapshot, cx);
            }
            aeris_market_runtime::MarketRuntimeEvent::StudyOutputsInvalidated(invalidated) => {
                self.apply_study_invalidation_message(&invalidated, cx);
            }
            aeris_market_runtime::MarketRuntimeEvent::StudyRemoved(removed) => {
                self.apply_study_removal_message(&removed, cx);
            }
            aeris_market_runtime::MarketRuntimeEvent::StudyStyleOverlay(overlay) => {
                if !self.chart_pane_controller.accept_study_publication(
                    overlay.generation.map(|generation| generation.0.get()),
                ) || self.studies.suppresses_output(overlay.study_id)
                {
                    return;
                }
                self.studies.record_overlay(&overlay);
                let colors = overlay
                    .bar_colors
                    .iter()
                    .map(|&(ts, color)| (ts, color.to_rgba_u32()))
                    .collect::<Vec<_>>();
                if self.studies.set_bar_colors(overlay.study_id, colors) {
                    self.sync_study_bar_colors_to_chart(cx);
                }
                self.apply_study_style_overlay(&overlay, cx);
            }
            aeris_market_runtime::MarketRuntimeEvent::StudySceneDelta(delta) => {
                if !self
                    .chart_pane_controller
                    .accept_study_publication(delta.generation.map(|generation| generation.0.get()))
                    || self.studies.suppresses_output(delta.study_id)
                {
                    return;
                }
                self.studies
                    .record_scene_deltas(delta.study_id, &delta.deltas);
                let converted = chart_state_codecs::chart_study_scene_deltas(&delta.deltas);
                if !converted.is_empty()
                    && let Some(chart) = &self.chart
                {
                    chart.update(cx, |chart, chart_cx| {
                        match chart.apply_study_scene_deltas(delta.study_id.get(), &converted) {
                            Ok(true) => chart_cx.notify(),
                            Ok(false) => {}
                            Err(error) => {
                                diagnostic!("Aeris study scene delta rejected: {error}");
                            }
                        }
                    });
                }
            }
            aeris_market_runtime::MarketRuntimeEvent::StudyAlertTriggered(alert) => {
                if let Some(generation) = alert.generation
                    && !self
                        .chart_pane_controller
                        .accept_publication(generation.0.get())
                {
                    return;
                }
                let detail = if alert.event.message.is_empty() {
                    format!("{}: {}", alert.study_identifier, alert.event.condition_id)
                } else {
                    format!("{}: {}", alert.study_identifier, alert.event.message)
                };
                cx.emit(PaneNoticeEvent::Post(notification_center::UserNotice {
                    key: notification_center::NoticeKey {
                        scope: cx.entity_id().as_u64(),
                        kind: "study_alert",
                    },
                    severity: notification_center::NoticeSeverity::Info,
                    tone: notification_center::NoticeTone::Info,
                    source: notification_center::NoticeSource::Pane(cx.entity_id().as_u64()),
                    title: tr!(panels::STUDY_SETTINGS),
                    detail,
                    action: None,
                    lifetime: notification_center::NoticeLifetime::Timed(Duration::from_secs(6)),
                }));
                cx.notify();
            }
            _ => diagnostic!("Aeris pane received an unexpected runtime study event"),
        }
    }

    fn apply_runtime_order_book(
        &mut self,
        event: aeris_market_runtime::MarketConsumerEvent,
        cx: &mut Context<Self>,
    ) {
        let aeris_market_runtime::MarketRuntimeEvent::OrderBookSnapshot(snapshot) = event.value
        else {
            diagnostic!("Aeris pane received an unexpected runtime order book event");
            return;
        };
        if !self
            .chart_pane_controller
            .accept_publication(snapshot.generation.0.get())
        {
            return;
        }
        let Some(product) = &self.product else {
            return;
        };
        // An ancillary malformed or stale image leaves the last valid depth
        // visible; it must never put the price chart into an error state.
        if let Some(frame) = engine_market_worker::runtime_order_book_frame(
            &snapshot,
            product,
            snapshot.generation.0.get(),
        ) {
            self.apply_order_book_frame(frame, cx);
        }
    }

    fn apply_order_book_frame(
        &mut self,
        frame: aeris_market_data::OrderBookFrame,
        cx: &mut Context<Self>,
    ) {
        if self
            .chart_pane_controller
            .accept_publication(frame.selection_generation)
        {
            let installed = self.order_book.update(cx, |order_book, order_book_cx| {
                order_book.replace_frame(frame, order_book_cx)
            });
            if installed {
                self.apply_order_book_to_chart(cx);
            }
        }
    }

    /// Projects the pane's current book, owned by its order-book view, into the chart's
    /// right-edge depth bars and depth heatmap while either indicator is shown. The heatmap
    /// records each book at the moment it reaches the pane.
    fn apply_order_book_to_chart(&self, cx: &mut Context<Self>) {
        let Some(chart) = &self.chart else {
            return;
        };
        let settings = chart.read(cx).order_flow_settings();
        let bars = settings.order_book_depth.is_some_and(|book| book.visible);
        let heatmap = settings
            .depth_heatmap
            .is_some_and(|heatmap| heatmap.visible);
        if !bars && !heatmap {
            return;
        }
        let Some((identity, depth)) = self
            .order_book
            .read(cx)
            .frame()
            .map(|frame| (frame.instrument_id.clone(), chart_order_book_depth(frame)))
        else {
            return;
        };
        let timestamp_micros = self.lifecycle.clock().wall_unix_nanos().div_euclid(1_000);
        let drawn = chart.update(cx, |chart, chart_cx| {
            let drawn = if let Some((tick_size, bids, asks)) = depth {
                let bars = if bars {
                    chart.apply_order_book_depth(&identity, tick_size, bids.clone(), asks.clone())
                } else {
                    Ok(())
                };
                let heatmap = if heatmap {
                    chart.apply_depth_heatmap(&identity, tick_size, timestamp_micros, bids, asks)
                } else {
                    Ok(())
                };
                bars.and(heatmap)
            } else {
                chart.clear_order_book_depth();
                chart.clear_depth_heatmap();
                Ok(())
            };
            chart_cx.notify();
            drawn
        });
        if let Err(error) = drawn {
            diagnostic!("Aeris order book could not be drawn on the chart: {error}");
        }
    }

    /// Removes the chart's drawn book and recorded book history when the pane's book stops or
    /// changes instrument.
    fn clear_chart_order_book_depth(&self, cx: &mut Context<Self>) {
        if let Some(chart) = &self.chart {
            chart.update(cx, |chart, chart_cx| {
                chart.clear_order_book_depth();
                chart.clear_depth_heatmap();
                chart_cx.notify();
            });
        }
    }

    fn current_runtime_series(&self) -> Result<BarSeriesKey, String> {
        let product = self
            .product
            .as_ref()
            .ok_or_else(|| tr!(workspace::STUDY_MARKET_UNAVAILABLE).to_string())?;
        engine_market_worker::series_key(product, self.interval)
    }

    /// Queues every automatic removal still waiting. A refused one arms the pane's study retry
    /// timer, so it is sent again without another market message.
    fn retry_automatic_study_removals(&mut self, cx: &mut Context<Self>) -> bool {
        let now = cx.background_executor().now();
        let market_worker = &self.market_worker;
        let dispatched = self
            .studies
            .dispatch_automatic_removals(now, |study_id| market_worker.try_remove_study(study_id));
        if !dispatched {
            self.arm_study_retry(cx);
        }
        dispatched
    }

    fn resolve_runtime_study_registration(
        &self,
        persisted: &WorkspaceChartStudyState,
        series: &BarSeriesKey,
    ) -> Result<NativeStudyRegistration, String> {
        match runtime_study_registration(persisted, series, self.studies.active()) {
            Ok(registration) => Ok(registration),
            Err(error) => {
                let telemetry_sink = self.study_editor.as_ref().and_then(|ed| {
                    (ed.selected_id.as_deref() == Some(persisted.identifier.as_str()))
                        .then(|| ed.telemetry_sink.clone())
                });
                if !persisted.identifier.starts_with("builtin.")
                    && let Ok(root) = aeris_platform_runtime::active_data_root()
                    && let Ok(registration) =
                        super::study_editor_store::StudyProjectStore::new(root.path())
                            .restore_wasm_study_registration_with_telemetry(
                                persisted,
                                series,
                                telemetry_sink,
                            )
                {
                    return Ok(registration);
                }
                Err(error)
            }
        }
    }

    fn dispatch_runtime_study(
        &mut self,
        mut state: PendingRuntimeStudyState,
        cx: &mut Context<Self>,
    ) -> Result<u64, Box<(PendingRuntimeStudyState, String)>> {
        if !self.retry_automatic_study_removals(cx) {
            return Err(Box::new((
                state,
                "Study cancellation is waiting for runtime capacity".to_string(),
            )));
        }
        let current_series = match self.current_runtime_series() {
            Ok(series) => series,
            Err(error) => return Err(Box::new((state, error))),
        };
        let registration =
            match self.resolve_runtime_study_registration(&state.persisted, &current_series) {
                Ok(registration) => registration,
                Err(error) => {
                    state.blocked = true;
                    return Err(Box::new((state, error)));
                }
            };
        state.resolved_chart_series =
            runtime_study_uses_current_chart(&state.persisted).then_some(current_series);
        match self.market_worker.try_register_study(registration) {
            Ok(sequence) => {
                self.studies.insert_pending(sequence, state);
                Ok(sequence)
            }
            Err(TrySendError::Full(_)) => Err(Box::new((
                state,
                "Study request queue is busy; try again".to_string(),
            ))),
            Err(TrySendError::Disconnected(_)) => Err(Box::new((
                state,
                "Study runtime is unavailable".to_string(),
            ))),
        }
    }

    fn dispatch_deferred_runtime_studies(&mut self, cx: &mut Context<Self>) {
        if self.chart.is_none() || self.studies.has_pending() {
            return;
        }
        let Some(index) = self.studies.next_deferred_index() else {
            return;
        };
        let series = self.current_runtime_series().ok();
        let now = cx.background_executor().now();
        if !self.studies.registration_due(series.as_ref(), now) {
            return;
        }
        let Some(state) = self.studies.take_deferred(index) else {
            return;
        };
        match self.dispatch_runtime_study(state, cx) {
            Ok(_) => {
                self.studies.registration_succeeded();
                cx.notify();
            }
            Err(error) => {
                let (state, reason) = *error;
                // A blocked study is never retried, so its one failure is reported now;
                // anything else waits before the same series is tried again.
                let report = state.blocked || self.studies.defer_registration(series, now);
                self.studies.return_deferred(index, state);
                if report {
                    diagnostic!("Aeris study could not be queued: {reason}");
                    Self::post_indicator_failure(
                        "study",
                        tr!(workspace::STUDY_UNAVAILABLE),
                        tr!(workspace::STUDY_QUEUE_FAILED),
                        cx,
                    );
                }
            }
        }
    }

    fn queue_runtime_study_reinitialization(
        &mut self,
        study_id: StudyInstanceId,
        series: BarSeriesKey,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if !self.retry_automatic_study_removals(cx) {
            return Err("Study cancellation is waiting for runtime capacity".to_string());
        }
        let persisted = self
            .studies
            .active_study(study_id)
            .map(|state| state.persisted.clone())
            .ok_or_else(|| "study is no longer active".to_string())?;
        let registration = self.resolve_runtime_study_registration(&persisted, &series)?;
        match self
            .market_worker
            .try_reinitialize_study(study_id, registration)
        {
            Ok(()) => {
                self.studies.begin_reinitialization(
                    study_id,
                    PendingStudyReinitialization {
                        series,
                        replacement_settings: None,
                    },
                );
                Ok(())
            }
            Err(TrySendError::Full(_)) => {
                Err("Study reinitialization queue is busy; retrying".to_string())
            }
            Err(TrySendError::Disconnected(_)) => Err("Study runtime is unavailable".to_string()),
        }
    }

    fn synchronize_runtime_studies(&mut self, cx: &mut Context<Self>) {
        self.dispatch_runtime_study_work(cx);
        self.arm_study_retry(cx);
    }

    /// Arms the pane's one study retry timer for the earliest deadline still holding a
    /// registration, automatic removal or reinitialization back, so the retry runs even when no
    /// market message arrives. Nothing is armed while no retry waits.
    fn arm_study_retry(&mut self, cx: &mut Context<Self>) {
        let now = cx.background_executor().now();
        let deadline = self.studies.next_retry_at(now);
        if deadline == self.study_retry.deadline {
            return;
        }
        self.study_retry.deadline = deadline;
        self.study_retry.task = deadline.map(|deadline| {
            let delay = deadline.saturating_duration_since(now);
            cx.spawn(async move |surface, cx| {
                cx.background_executor().timer(delay).await;
                if let Err(error) = surface.update(cx, |surface, surface_cx| {
                    surface.retry_due_studies(deadline, surface_cx);
                }) && surface.upgrade().is_some()
                {
                    diagnostic!("Live pane could not run its study retry: {error}");
                }
            })
        });
    }

    fn retry_due_studies(&mut self, deadline: Instant, cx: &mut Context<Self>) {
        if self.study_retry.deadline != Some(deadline) {
            return;
        }
        self.study_retry = StudyRetryTimer::default();
        self.synchronize_runtime_studies(cx);
    }

    fn dispatch_runtime_study_work(&mut self, cx: &mut Context<Self>) {
        if !self.retry_automatic_study_removals(cx) {
            return;
        }
        self.dispatch_deferred_runtime_studies(cx);
        let Ok(series) = self.current_runtime_series() else {
            return;
        };
        let now = cx.background_executor().now();
        let stale = self
            .studies
            .stale_studies(&series, now, runtime_study_uses_current_chart);
        for study_id in stale {
            if let Err(reason) =
                self.queue_runtime_study_reinitialization(study_id, series.clone(), cx)
                && self
                    .studies
                    .defer_reinitialization(study_id, series.clone(), now)
            {
                diagnostic!("Aeris study could not be updated: {reason}");
                Self::post_indicator_failure(
                    "study",
                    tr!(workspace::STUDY_UNAVAILABLE),
                    tr!(workspace::STUDY_UPDATE_FAILED),
                    cx,
                );
            }
        }
    }

    fn apply_study_registered(
        &mut self,
        request_sequence: u64,
        study_id: StudyInstanceId,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = self.studies.take_pending(request_sequence) else {
            return;
        };
        let runtime_state = RuntimeStudyState {
            study_id,
            persisted: state.persisted.clone(),
            resolved_chart_series: state.resolved_chart_series,
        };
        if state.remove_on_registration {
            self.studies.activate_for_removal(runtime_state);
            if !self.retry_automatic_study_removals(cx) {
                // The pending removal stays owned by StudiesController and its retry
                // deadline sends it again.
                diagnostic!("Automatic study removal is waiting for market worker capacity");
            }
            self.persistence.mark_dirty();
            cx.notify();
            return;
        }
        self.studies.activate(runtime_state);
        if state.persist_on_registration {
            self.persistence.mark_dirty();
        }
        if let Some(dialog) = self.study_editor.as_mut()
            && dialog.selected_id.as_deref() == Some(state.persisted.identifier.as_str())
        {
            dialog.status_message =
                Some(format!("Live on chart: `{}`", state.persisted.identifier));
        }
        if let Some(chart) = &self.chart {
            chart.update(cx, |chart, chart_cx| {
                if chart.set_study_visible(study_id.get(), state.persisted.visible) {
                    chart_cx.notify();
                }
            });
        }
        Self::clear_indicator_failure("study", cx);
        self.synchronize_runtime_studies(cx);
        cx.notify();
    }

    fn apply_study_registration_failed(
        &mut self,
        request_sequence: u64,
        message: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = self.studies.take_pending(request_sequence) else {
            return;
        };
        diagnostic!(
            "Aeris study registration failed for {}: {message}",
            state.persisted.identifier
        );
        if let Some(dialog) = self.study_editor.as_mut()
            && dialog.selected_id.as_deref() == Some(state.persisted.identifier.as_str())
        {
            dialog.status_message = Some(format!("Chart rejected study: {message}"));
            dialog.console_open = true;
        }
        if state.persist_on_registration {
            self.persistence.mark_dirty();
        }
        if state.remove_on_registration {
            cx.notify();
            return;
        }
        if !state.persist_on_registration {
            self.studies.push_front_blocked(state);
        }
        Self::post_indicator_failure(
            "study",
            tr!(workspace::STUDY_UNAVAILABLE),
            tr!(workspace::STUDY_ADD_FAILED),
            cx,
        );
    }

    fn apply_study_reinitialized(&mut self, study_id: StudyInstanceId, cx: &mut Context<Self>) {
        let Some(persisted_changed) = self.studies.complete_reinitialization(study_id) else {
            return;
        };
        if persisted_changed {
            self.persistence.mark_dirty();
        }
        Self::clear_indicator_failure("study", cx);
        self.send_queued_study_settings(study_id, cx);
        cx.notify();
    }

    fn apply_study_reinitialization_failure(
        &mut self,
        study_id: StudyInstanceId,
        cx: &mut Context<Self>,
    ) {
        self.studies
            .reject_reinitialization(study_id, cx.background_executor().now());
        self.arm_study_retry(cx);
        if let Some(dialog) = self.study_settings_dialog_mut()
            && dialog.study_id == study_id
        {
            dialog.message = Some(tr!(workspace::STUDY_SETTINGS_APPLY_FAILED).into());
        }
        Self::post_study_failure(tr!(workspace::STUDY_SETTINGS_APPLY_FAILED), cx);
        self.send_queued_study_settings(study_id, cx);
    }

    fn apply_study_output_message(
        &mut self,
        snapshot: &aeris_market_runtime::MarketStudyOutputSnapshot,
        cx: &mut Context<Self>,
    ) {
        if self
            .chart_pane_controller
            .accept_study_publication(snapshot.generation.map(|generation| generation.0.get()))
        {
            if !self.studies.suppresses_output(snapshot.study_id) {
                self.studies.record_output(snapshot);
            }
            self.apply_study_output(snapshot, cx);
            if self.study_editor.is_some() {
                self.sync_strategy_tester_charts(true, cx);
            }
        }
    }

    fn apply_study_invalidation_message(
        &mut self,
        invalidated: &aeris_market_runtime::MarketStudyOutputsInvalidated,
        cx: &mut Context<Self>,
    ) {
        if self
            .chart_pane_controller
            .accept_study_publication(invalidated.generation.map(|generation| generation.0.get()))
        {
            self.apply_study_invalidated(invalidated, cx);
        }
    }

    fn apply_study_removal_message(
        &mut self,
        removed: &aeris_market_runtime::MarketStudyRemoved,
        cx: &mut Context<Self>,
    ) {
        if self
            .chart_pane_controller
            .accept_study_publication(removed.generation.map(|generation| generation.0.get()))
        {
            self.apply_study_removed(removed, cx);
        }
    }

    fn apply_study_removal_failure(&mut self, study_id: StudyInstanceId, cx: &mut Context<Self>) {
        if !self.studies.removal_failed(study_id) {
            Self::post_indicator_failure(
                "study",
                tr!(workspace::STUDY_UNAVAILABLE),
                tr!(workspace::STUDY_REMOVE_FAILED),
                cx,
            );
        }
        cx.notify();
    }

    #[allow(clippy::too_many_lines)]
    fn apply_study_output(
        &self,
        snapshot: &aeris_market_runtime::MarketStudyOutputSnapshot,
        cx: &mut Context<Self>,
    ) {
        if self.studies.suppresses_output(snapshot.study_id) {
            return;
        }
        let Some(chart) = &self.chart else {
            return;
        };
        let is_new_study_on_chart = chart
            .read(cx)
            .study_visible(snapshot.study_id.get())
            .is_none();
        let value_format = if is_new_study_on_chart
            && !snapshot.study_identifier.starts_with("builtin.")
            && let Ok(root) = aeris_platform_runtime::active_data_root()
        {
            Some(
                super::study_editor_store::StudyProjectStore::new(root.path())
                    .load_study_value_format(&snapshot.study_identifier),
            )
        } else {
            None
        };
        let visible = chart
            .read(cx)
            .study_visible(snapshot.study_id.get())
            .or_else(|| {
                self.studies
                    .active_study(snapshot.study_id)
                    .map(|state| state.persisted.visible)
            });
        // Every study has host-owned style settings, so the legend always offers them.
        let settings_available = true;
        let line_width = self.studies.active_study(snapshot.study_id).map_or_else(
            || default_study_line_width(&snapshot.study_identifier),
            |state| persisted_study_line_width(&state.persisted),
        );
        let output_colors = self
            .studies
            .active_study(snapshot.study_id)
            .map(|state| persisted_study_output_colors(&state.persisted))
            .unwrap_or_default();
        let pane_key = self
            .studies
            .active_study(snapshot.study_id)
            .map(|state| state.persisted.local_id);
        chart.update(cx, |chart, chart_cx| {
            if let Some(key) = pane_key {
                chart.set_study_pane_key(snapshot.study_id.get(), key);
            }
            if let Some(fmt) = value_format {
                chart.set_study_value_format(snapshot.study_id.get(), fmt);
            }
            chart.set_study_line_width(snapshot.study_id.get(), line_width);
            chart.set_study_output_colors(snapshot.study_id.get(), &output_colors);
            let output_presentation =
                self.studies
                    .retained_overlay(snapshot.study_id)
                    .and_then(|ov| {
                        ov.output_presentations.iter().find_map(|&(idx, pres)| {
                            (idx == snapshot.output_id.output_index).then_some(pres)
                        })
                    });
            match chart.install_study_output(
                snapshot.study_id.get(),
                snapshot.output_id.output_index,
                ChartStudyOutputDescriptor {
                    title: &snapshot.output.title,
                    legend_label: snapshot.output.legend_label.as_deref(),
                    plot: chart_study_plot(snapshot.output.plot),
                    pane: chart_study_pane(snapshot.output.pane),
                    scale: chart_study_scale(snapshot.output.scale),
                    settings_available,
                    threshold_region: chart_study_threshold(snapshot.output.threshold_region),
                    point_style: chart_study_point_style(snapshot.output.point_style),
                    input_requirements: chart_study_input_requirements(
                        snapshot.stream_requirements,
                    ),
                },
                snapshot.series.generation(),
                snapshot.series.timestamps(),
                snapshot.series.values(),
            ) {
                Ok(true) => {
                    if let Some(visible) = visible {
                        chart.set_study_visible(snapshot.study_id.get(), visible);
                    }
                    if let Some(pres) = output_presentation {
                        if pres.line_width.is_some() {
                            chart.set_study_output_line_width(
                                snapshot.study_id.get(),
                                snapshot.output_id.output_index,
                                pres.line_width,
                            );
                        }
                        chart.set_study_output_presentation(
                            snapshot.study_id.get(),
                            snapshot.output_id.output_index,
                            aeris_chart_integration::ChartStudyOutputPresentation {
                                line_style: pres
                                    .line_style
                                    .map(chart_state_codecs::chart_study_line_style),
                                bar_offset: pres.bar_offset,
                                histbase: pres.histbase,
                                precision: pres.precision,
                                price_line_visible: pres.price_line_visible,
                                last_value_visible: pres.last_value_visible,
                            },
                        );
                    }
                    if snapshot.output.point_style == StudyPointStyle::PerPoint {
                        let sparse = snapshot.series.point_colors();
                        let packed = if sparse.is_empty() {
                            None
                        } else {
                            let mut colors = vec![0u32; snapshot.series.len()];
                            for (&index, &color) in sparse {
                                if let Some(slot) = colors.get_mut(index) {
                                    *slot = color.to_rgba_u32();
                                }
                            }
                            Some(colors)
                        };
                        chart.set_study_output_point_colors(
                            snapshot.study_id.get(),
                            snapshot.output_id.output_index,
                            packed,
                        );
                    }
                    chart_cx.notify();
                }
                Ok(false) => {}
                Err(error) => {
                    diagnostic!("Aeris study output could not be displayed: {error}");
                }
            }
        });
    }

    #[allow(clippy::too_many_lines)]
    fn apply_study_style_overlay(
        &mut self,
        overlay: &aeris_market_runtime::MarketStudyStyleOverlay,
        cx: &mut Context<Self>,
    ) {
        if self.chart.is_none() {
            return;
        }
        let bg_colors = overlay
            .background_colors
            .iter()
            .map(|&(ts, color)| (ts, color.to_rgba_u32()))
            .collect::<Vec<_>>();
        let levels = overlay
            .levels
            .iter()
            .filter_map(|level| {
                let value =
                    level.value.mantissa.to_f64()? / 10_f64.powi(i32::from(level.value.scale));
                Some(aeris_chart_integration::ChartStudyLevel {
                    value,
                    color_rgba: level.color.to_rgba_u32(),
                    style: chart_state_codecs::chart_study_line_style(level.style),
                    title: level.title.clone(),
                })
            })
            .collect::<Vec<_>>();
        let fills = overlay
            .fills
            .iter()
            .enumerate()
            .map(|(idx, fill)| {
                let bottom_color_rgba = overlay
                    .fill_bottom_colors
                    .get(idx)
                    .copied()
                    .flatten()
                    .map(aeris_market_runtime::study::StudyColor::to_rgba_u32);
                let per_bar_colors = overlay
                    .fill_bar_colors
                    .get(idx)
                    .map(|bars| {
                        bars.iter()
                            .map(|&(ts, c)| (ts, c.to_rgba_u32()))
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                aeris_chart_integration::ChartStudyFill {
                    first_output_index: fill.first_output_index,
                    second_output_index: fill.second_output_index,
                    color_rgba: fill.color.to_rgba_u32(),
                    bottom_color_rgba,
                    per_bar_colors,
                }
            })
            .collect::<Vec<_>>();
        let presentations = overlay.output_presentations.clone();
        let candles = overlay
            .candles
            .iter()
            .map(|c| aeris_chart_integration::ChartStudyCandleBar {
                timestamp_unix_nanos: c.timestamp_unix_nanos,
                open: c.open,
                high: c.high,
                low: c.low,
                close: c.close,
                body_color_rgba: c
                    .body_color
                    .map(aeris_market_runtime::study::StudyColor::to_rgba_u32),
                wick_color_rgba: c
                    .wick_color
                    .map(aeris_market_runtime::study::StudyColor::to_rgba_u32),
                border_color_rgba: c
                    .border_color
                    .map(aeris_market_runtime::study::StudyColor::to_rgba_u32),
            })
            .collect::<Vec<_>>();
        let candles_as_bars = overlay.candles_as_bars;
        let study_id = overlay.study_id.get();
        let retained_output = self
            .studies
            .retained_outputs()
            .find(|snap| snap.study_id == overlay.study_id);
        let fallback_spec = if retained_output.is_none()
            && !candles.is_empty()
            && !overlay.study_identifier.starts_with("builtin.")
        {
            aeris_platform_runtime::active_data_root()
                .ok()
                .and_then(|root| {
                    let (lib, _) =
                        super::study_editor_store::StudyProjectStore::new(root.path())
                            .load_library();
                    lib.get(&overlay.study_identifier).map(|proj| {
                        let source = proj.last_good_source.as_deref().unwrap_or(&proj.source);
                        super::study_editor_store::parse_study_source_spec(
                            source,
                            &proj.manifest.name,
                        )
                    })
                })
        } else {
            None
        };
        let candle_pane = retained_output
            .map(|snap| chart_study_pane(snap.output.pane))
            .or_else(|| fallback_spec.as_ref().map(|spec| chart_study_pane(spec.pane)))
            .unwrap_or(aeris_chart_integration::ChartStudyPaneTarget::Price);
        let candle_scale = retained_output.map_or(
            aeris_chart_integration::ChartStudyScaleTarget::Primary,
            |snap| chart_study_scale(snap.output.scale),
        );
        let candle_title = retained_output
            .map(|snap| snap.output.title.clone())
            .filter(|title| !title.is_empty())
            .or_else(|| {
                fallback_spec.as_ref().and_then(|spec| {
                    spec.short_title
                        .as_deref()
                        .or(spec.declared_title.as_deref())
                        .filter(|t| !t.trim().is_empty())
                        .map(str::to_owned)
                        .or_else(|| {
                            spec.outputs
                                .first()
                                .map(|out| out.title.clone())
                                .filter(|t| !t.trim().is_empty())
                        })
                })
            })
            .unwrap_or_else(|| overlay.study_identifier.clone());
        let candle_generation = if candles.is_empty() {
            overlay.generation.map_or(1, |g| g.0.get().max(1))
        } else {
            self.studies.next_candle_generation(overlay.study_id)
        };
        let Some(chart) = &self.chart else {
            return;
        };
        chart.update(cx, |chart, chart_cx| {
            let mut changed = false;
            match chart.set_study_overlay(study_id, bg_colors, levels, fills) {
                Ok(applied) => changed |= applied,
                Err(error) => diagnostic!("Aeris study overlay rejected: {error}"),
            }
            for (output_idx, pres) in presentations {
                if pres.line_width.is_some() {
                    changed |=
                        chart.set_study_output_line_width(study_id, output_idx, pres.line_width);
                }
                changed |= chart.set_study_output_presentation(
                    study_id,
                    output_idx,
                    aeris_chart_integration::ChartStudyOutputPresentation {
                        line_style: pres
                            .line_style
                            .map(chart_state_codecs::chart_study_line_style),
                        bar_offset: pres.bar_offset,
                        histbase: pres.histbase,
                        precision: pres.precision,
                        price_line_visible: pres.price_line_visible,
                        last_value_visible: pres.last_value_visible,
                    },
                );
            }
            if !candles.is_empty() {
                // Dedicated slot 15 hosts custom study OHLC candles without colliding with scalar outputs 0..14.
                match chart.set_study_candles(
                    study_id,
                    15,
                    &candle_title,
                    candle_pane,
                    candle_scale,
                    candles_as_bars,
                    candle_generation,
                    &candles,
                ) {
                    Ok(applied) => changed |= applied,
                    Err(error) => diagnostic!("Aeris study candles rejected: {error}"),
                }
            }
            if changed {
                chart_cx.notify();
            }
        });
    }

    fn replay_retained_studies_to_chart(&mut self, cx: &mut Context<Self>) {
        if self.chart.is_none() {
            return;
        }
        let outputs: Vec<_> = self.studies.retained_outputs().cloned().collect();
        for snapshot in &outputs {
            self.apply_study_output(snapshot, cx);
        }
        let overlays: Vec<_> = self.studies.retained_overlays().cloned().collect();
        for overlay in &overlays {
            self.apply_study_style_overlay(overlay, cx);
        }
        let merged_bars = self.studies.merged_bar_colors();
        if !merged_bars.is_empty() {
            self.sync_study_bar_colors_to_chart(cx);
        }
        let scenes = self.studies.retained_scene_deltas();
        if !scenes.is_empty()
            && let Some(chart) = &self.chart
        {
            chart.update(cx, |chart, chart_cx| {
                let mut changed = false;
                for (study_id, deltas) in &scenes {
                    let converted = chart_state_codecs::chart_study_scene_deltas(deltas);
                    if !converted.is_empty()
                        && let Ok(applied) =
                            chart.apply_study_scene_deltas(study_id.get(), &converted)
                    {
                        changed |= applied;
                    }
                }
                if changed {
                    chart_cx.notify();
                }
            });
        }
    }

    fn apply_study_removed(
        &mut self,
        removed: &aeris_market_runtime::MarketStudyRemoved,
        cx: &mut Context<Self>,
    ) {
        let study_ids = removed
            .study_ids
            .iter()
            .map(|study_id| study_id.get())
            .collect::<Vec<_>>();
        let removed_runtime = self.studies.remove_runtime_subtree(&removed.study_ids);
        if removed_runtime {
            self.persistence.mark_dirty();
            Self::clear_indicator_failure("study", cx);
        }
        if self
            .study_settings_dialog()
            .is_some_and(|dialog| removed.study_ids.contains(&dialog.study_id))
        {
            self.indicator_settings_dialog = None;
        }
        if let Some(chart) = &self.chart {
            let merged_bar_colors = self.studies.merged_bar_colors();
            chart.update(cx, |chart, chart_cx| {
                let mut changed = chart.remove_study_outputs(&study_ids);
                changed |= chart.set_study_bar_colors(&merged_bar_colors);
                if changed {
                    chart_cx.notify();
                }
            });
        }
    }

    fn sync_study_bar_colors_to_chart(&self, cx: &mut Context<Self>) {
        let Some(chart) = &self.chart else {
            return;
        };
        let merged = self.studies.merged_bar_colors();
        chart.update(cx, |chart, chart_cx| {
            if chart.set_study_bar_colors(&merged) {
                chart_cx.notify();
            }
        });
    }

    fn apply_study_invalidated(
        &mut self,
        invalidated: &aeris_market_runtime::MarketStudyOutputsInvalidated,
        cx: &mut Context<Self>,
    ) {
        self.studies
            .invalidate_study_outputs(&invalidated.study_ids);
        let Some(chart) = &self.chart else {
            return;
        };
        let study_ids = invalidated
            .study_ids
            .iter()
            .map(|study_id| study_id.get())
            .collect::<Vec<_>>();
        let merged_bar_colors = self.studies.merged_bar_colors();
        chart.update(cx, |chart, chart_cx| {
            let mut changed = chart.remove_study_outputs(&study_ids);
            changed |= chart.set_study_bar_colors(&merged_bar_colors);
            if changed {
                chart_cx.notify();
            }
        });
    }

    fn apply_series_state_message(
        &mut self,
        generation: u64,
        state: ChartState,
        message: String,
        cx: &mut Context<Self>,
    ) {
        if self.chart_pane_controller.accept_series_state(generation) {
            self.apply_market_state_message(state, message, cx);
        }
    }

    fn apply_runtime_series_state(
        &mut self,
        event: aeris_market_runtime::MarketConsumerEvent,
        cx: &mut Context<Self>,
    ) {
        use aeris_market_runtime::SeriesLoadState;

        let aeris_market_runtime::MarketRuntimeEvent::SeriesState(state) = event.value else {
            diagnostic!("Aeris pane received an unexpected runtime readiness event");
            return;
        };
        if !self
            .chart_pane_controller
            .accept_series_state(state.generation.0.get())
        {
            return;
        }
        if state.presentation
            == Some(aeris_market_runtime::SeriesPresentationStatus::HistoryUnavailable)
        {
            // The runtime owns this phase: bars come from the live trade
            // stream while one slow covering-history probe stays armed.
            self.apply_market_state_message(
                ChartState::HistoryUnavailable,
                state
                    .detail
                    .unwrap_or_else(|| "History unavailable; showing live bars".to_string()),
                cx,
            );
            return;
        }
        let projected = match state.state {
            SeriesLoadState::Live => {
                Some((ChartState::Ready, "Market history/live handoff is current"))
            }
            SeriesLoadState::Ready => Some((
                ChartState::Loading,
                "Market history is loaded; connecting the live edge",
            )),
            SeriesLoadState::Resolving => Some((
                ChartState::Loading,
                "Market runtime is loading current coverage",
            )),
            SeriesLoadState::Partial if self.chart_state.awaits_engine_readiness() => Some((
                ChartState::Loading,
                "Market runtime is loading current coverage",
            )),
            SeriesLoadState::Empty => Some((
                ChartState::AwaitingData,
                "Market has no history for this period yet",
            )),
            SeriesLoadState::Failed => Some((ChartState::Error, "Market realtime failed")),
            SeriesLoadState::Partial | SeriesLoadState::Superseded => None,
        };
        if let Some((chart_state, fallback)) = projected {
            self.apply_market_state_message(
                chart_state,
                state.detail.unwrap_or_else(|| fallback.to_string()),
                cx,
            );
        }
    }

    fn apply_runtime_series_status(
        &mut self,
        event: aeris_market_runtime::MarketConsumerEvent,
        cx: &mut Context<Self>,
    ) {
        match &event.value {
            aeris_market_runtime::MarketRuntimeEvent::SeriesState(_) => {
                self.apply_runtime_series_state(event, cx);
            }
            aeris_market_runtime::MarketRuntimeEvent::DemandError(_) => {
                self.apply_runtime_demand_error(event, cx);
            }
            _ => diagnostic!("Aeris pane received an unexpected runtime series status"),
        }
    }

    fn apply_runtime_demand_error(
        &mut self,
        event: aeris_market_runtime::MarketConsumerEvent,
        cx: &mut Context<Self>,
    ) {
        let aeris_market_runtime::MarketRuntimeEvent::DemandError(error) = event.value else {
            diagnostic!("Aeris pane received an unexpected runtime demand error");
            return;
        };
        if !self
            .chart_pane_controller
            .accept_series_state(error.generation.0.get())
        {
            return;
        }
        match error.scope {
            aeris_market_runtime::MarketDemandErrorScope::Series => {}
            aeris_market_runtime::MarketDemandErrorScope::OlderHistory => {
                diagnostic!("Aeris chart older history is unavailable");
                self.bar_replay_history_exhausted(cx);
                return;
            }
            aeris_market_runtime::MarketDemandErrorScope::HistoryStart => {
                self.bar_replay_history_exhausted(cx);
                return;
            }
        }
        let state = if error.code == aeris_market_runtime::EngineFaultCode::Retryable {
            ChartState::Recovering
        } else {
            ChartState::Error
        };
        self.apply_market_state_message(state, error.detail, cx);
    }

    fn apply_market_state_message(
        &mut self,
        state: ChartState,
        message: String,
        cx: &mut Context<Self>,
    ) {
        let engine_provider = super::provider_presentation(self.provider).is_some();
        if state == ChartState::Error && engine_provider {
            let restoring_chart = self.chart_pane_controller.chart_needs_replacement()
                && self.chart.is_some()
                && self.chart_pane_controller.has_restore_target();
            let instrument_changed = self.chart_pane_controller.has_restore_target()
                && self.chart_pane_controller.restore_product() != self.product.as_ref();
            self.chart_pane_controller.clear();
            self.market_state.symbol_selection_pending = false;
            if restoring_chart {
                self.restore_previous_selection_after_failure(cx);
                // The displayed chart still belongs to the previous selection.
                // A rejected replacement is a selection failure, not a failure
                // of that chart; keep it usable while its demand is restored.
                self.clear_chart_failure(cx);
                self.chart_state = ChartState::Ready;
                if instrument_changed {
                    Self::post_symbol_selection_notice(
                        self.provider,
                        tr!(workspace::MARKET_SELECTION_FAILED),
                        cx,
                    );
                } else {
                    Self::post_indicator_failure(
                        "series_selection",
                        tr!(workspace::TIMEFRAME_UNAVAILABLE),
                        tr!(workspace::MARKET_HISTORY_FAILED),
                        cx,
                    );
                }
                cx.notify();
                return;
            }
            self.chart_pane_controller.finish_replacement();
        } else if engine_provider && state == ChartState::Ready {
            if !self.chart_pane_controller.chart_needs_replacement() {
                self.chart_pane_controller.finish_replacement();
            }
            self.market_state.symbol_selection_pending = false;
        } else if engine_provider && state == ChartState::HistoryUnavailable {
            // The selection is installed and live; only covering history is
            // still catching up, so the instrument handoff is covered.
            self.market_state.symbol_selection_pending = false;
        } else if engine_provider && state == ChartState::AwaitingData {
            // Coverage may arrive before readiness; keep the instrument handoff
            // covered until both have arrived.
            self.market_state.symbol_selection_pending = false;
        }
        self.set_chart_state(state, message, cx);
    }

    fn apply_market_connection_message(
        &mut self,
        generation: u64,
        state: FeedConnectionState,
        transport_rtt_nanos: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        if !self.chart_pane_controller.accept_publication(generation) {
            return;
        }
        self.provider_transport_rtt_nanos = if state == FeedConnectionState::Streaming {
            transport_rtt_nanos
        } else {
            None
        };
        self.apply_connection_state(state, cx);
    }

    fn apply_runtime_provider_state(
        &mut self,
        event: aeris_market_runtime::MarketConsumerEvent,
        generation: u64,
        cx: &mut Context<Self>,
    ) {
        let aeris_market_runtime::MarketRuntimeEvent::ProviderState(state) = event.value else {
            diagnostic!("Aeris pane received an unexpected runtime provider event");
            return;
        };
        if self
            .product
            .as_ref()
            .is_none_or(|product| product.provider != state.provider)
        {
            return;
        }
        let connection = match state.state {
            aeris_market_runtime::ProviderConnectionState::Disconnected => {
                FeedConnectionState::Disconnected
            }
            aeris_market_runtime::ProviderConnectionState::Connecting => {
                FeedConnectionState::Discovering
            }
            aeris_market_runtime::ProviderConnectionState::Online => FeedConnectionState::Streaming,
            aeris_market_runtime::ProviderConnectionState::Recovering => {
                FeedConnectionState::Recovering
            }
            aeris_market_runtime::ProviderConnectionState::Failed => FeedConnectionState::Stopped,
        };
        self.apply_market_connection_message(generation, connection, state.transport_rtt_nanos, cx);
    }

    fn apply_runtime_catalog_event(
        &mut self,
        event: aeris_market_runtime::MarketConsumerEvent,
        cx: &mut Context<Self>,
    ) {
        if let Some(event) = project_provider_catalog_event(event.value) {
            self.apply_catalog_event(event, cx);
        }
    }

    fn confirm_catalog_selection(&mut self, command_generation: u64) -> bool {
        usize_generation(command_generation).is_some_and(|generation| {
            self.symbol_entry
                .browser_mut()
                .confirm_selection(generation)
        })
    }

    fn consume_catalog_search_authorization(&mut self) {
        if let Some((provider, search_generation)) = self
            .symbol_entry
            .browser()
            .selected()
            .map(|selection| (selection.provider, selection.search_generation))
        {
            self.symbol_entry
                .browser_mut()
                .consume_completed_search(provider, search_generation);
        }
    }

    fn apply_catalog_switch(
        &mut self,
        sequence: u64,
        browser_generation: u64,
        instrument: InstallProviderInstrument,
        interval: ChartInterval,
        cx: &mut Context<Self>,
    ) {
        if !self.chart_pane_controller.is_pending(sequence)
            || !self.confirm_catalog_selection(browser_generation)
        {
            return;
        }
        Self::clear_symbol_selection_notice(cx);
        self.symbol_entry.forget_pending_selection();
        self.consume_catalog_search_authorization();
        self.market_state.symbol_selection_pending = false;
        self.pending_linked_instrument = Some(instrument.clone());
        self.chart_pane_controller
            .set_pending_target(sequence, interval, Some(instrument));
        self.commit_pending_selection(sequence, cx);
    }

    fn reject_catalog_switch(
        &mut self,
        sequence: u64,
        browser_generation: u64,
        cx: &mut Context<Self>,
    ) {
        let provider = self
            .symbol_entry
            .browser()
            .pending_selection_provider()
            .unwrap_or(self.provider);
        if self.chart_pane_controller.reject(sequence)
            && usize_generation(browser_generation).is_some_and(|generation| {
                self.symbol_entry.browser_mut().reject_selection(generation)
            })
        {
            self.market_state.symbol_selection_pending = false;
            self.symbol_entry.forget_pending_selection();
            Self::post_symbol_selection_notice(
                provider,
                tr!(workspace::MARKET_SELECTION_FAILED),
                cx,
            );
            cx.notify();
        }
    }

    fn reject_pending_engine_selection(&mut self, sequence: u64, cx: &mut Context<Self>) {
        let failed_interval = self.chart_pane_controller.pending_interval();
        let instrument_switch = self.chart_pane_controller.pending_product().is_some();
        if !self.chart_pane_controller.reject(sequence) {
            return;
        }
        self.pending_linked_instrument = None;
        self.pending_linked_interval = None;
        self.market_state.symbol_selection_pending = false;
        self.chart_state = if self.chart.is_some() {
            ChartState::Ready
        } else {
            ChartState::Loading
        };
        if !instrument_switch && failed_interval.is_some_and(|interval| interval != self.interval) {
            Self::post_indicator_failure(
                "series_selection",
                tr!(workspace::TIMEFRAME_UNAVAILABLE),
                tr!(workspace::MARKET_HISTORY_FAILED),
                cx,
            );
        } else {
            Self::post_symbol_selection_notice(
                self.provider,
                tr!(workspace::MARKET_SELECTION_FAILED),
                cx,
            );
        }
        cx.notify();
    }

    /// Commits the exact pending selection's identity without touching the chart.
    ///
    /// The selection outcome says "everything after this belongs to the new
    /// selection". The chart the trader is looking at is left on screen — still
    /// its own series, still correct — under a loading notice, and is replaced
    /// in `apply_publication` when the replacement's covering snapshot arrives.
    /// Dropping it here is what produced the blank surface on every switch.
    pub(super) fn commit_pending_selection(&mut self, sequence: u64, cx: &mut Context<Self>) {
        if super::provider_presentation(self.provider).is_none()
            || !self.chart_pane_controller.accept(sequence)
        {
            return;
        }
        self.chart_pane_controller
            .remember_previous_selection(self.product.clone(), self.interval);
        self.restore_descriptor.clone_from(&self.descriptor);
        self.restore_provider_display_name
            .clone_from(&self.provider_display_name);
        let bound = self
            .pending_descriptor
            .as_ref()
            .is_some_and(|(bound, _)| *bound == sequence);
        if bound {
            self.descriptor = self
                .pending_descriptor
                .take()
                .map(|(_, descriptor)| descriptor);
            self.provider_display_name = self
                .pending_provider_display_name
                .take()
                .map(|(_, name)| name);
        }
        // Capture presentation against the chart's current instrument before
        // mutating the pending selection. Timeframe replacement can reuse
        // drawings; a symbol replacement must not carry price-anchored drawings
        // onto another instrument.
        self.retain_chart_presentation(cx);
        if let Some(target) = self.chart_pane_controller.take_pending_target() {
            self.interval = target.interval;
            self.persistence.mark_dirty();
            if let Some(requested) = target.product {
                // A watchlist or linked request carries terms saved when it was added; a
                // provider whose price increment follows the price level has moved on since.
                // The runtime's bound terms for this selection are the current ones.
                let product = self
                    .descriptor
                    .as_ref()
                    .map(|descriptor| &descriptor.instrument)
                    .filter(|instrument| {
                        bound
                            && instrument.provider == requested.provider
                            && instrument.instrument_id == requested.instrument_id
                    })
                    .cloned()
                    .unwrap_or(requested);
                // Selections only come from providers the menu lists.
                if let Some(provider) = ProviderId::find(&product.provider)
                    && provider != self.provider
                {
                    self.provider = provider;
                    self.order_book.update(cx, |order_book, order_book_cx| {
                        order_book.set_order_queues_offered(
                            super::provider_order_queues_available(provider),
                            order_book_cx,
                        );
                    });
                }
                self.product = Some(product);
                self.market_session_status = None;
                // Price levels belong to one instrument: a product switch drops
                // the old book back to loading instead of showing BTC levels
                // under an ETH selection. Interval-only switches keep the book.
                self.order_book.update(cx, |order_book, order_book_cx| {
                    order_book.clear(order_book_cx);
                });
                self.clear_chart_order_book_depth(cx);
                self.order_flow.clear_instrument();
            }
        }
        self.persistence.forget_viewports();
        self.chart_state = ChartState::Loading;
        self.sync_order_book_demand(cx);
        self.open_interest_refresh.cancel();
        self.liquidations_refresh.cancel();
        cx.notify();
    }

    /// Restores the selection a failed switch was replacing.
    ///
    /// The chart on screen is still the previous series, so restoring means
    /// re-stating its demand and reporting an actionable error over it — never
    /// leaving the trader on a surface with no data and no way back.
    fn restore_previous_selection_after_failure(&mut self, cx: &mut Context<Self>) {
        let Some(previous) = self.chart_pane_controller.take_restore_target() else {
            return;
        };
        let product = previous.product;
        let interval = previous.interval;
        if let Some(provider) = product
            .as_ref()
            .and_then(|product| ProviderId::find(&product.provider))
            && provider != self.provider
        {
            self.provider = provider;
            self.order_book.update(cx, |order_book, order_book_cx| {
                order_book.set_order_queues_offered(
                    super::provider_order_queues_available(provider),
                    order_book_cx,
                );
            });
        }
        self.product.clone_from(&product);
        self.descriptor = self.restore_descriptor.take().or_else(|| {
            product
                .as_ref()
                .and_then(engine_market_worker::initial_descriptor)
        });
        self.provider_display_name = self.restore_provider_display_name.take().or_else(|| {
            product.as_ref().map(|product| {
                engine_market_worker::runtime_provider_display_name(&product.provider).to_string()
            })
        });
        self.pending_descriptor = None;
        self.pending_provider_display_name = None;
        self.interval = interval;
        self.persistence.mark_dirty();
        self.chart_pane_controller.clear();
        self.order_book.update(cx, |order_book, order_book_cx| {
            order_book.clear(order_book_cx);
        });
        self.clear_chart_order_book_depth(cx);
        self.order_flow.clear_instrument();
        let restored = product.and_then(|product| {
            self.market_worker
                .try_select_instrument(product, interval)
                .ok()
        });
        if let Some(sequence) = restored {
            self.chart_pane_controller.request(sequence);
            self.chart_pane_controller
                .set_pending_target(sequence, interval, None);
        }
        cx.notify();
    }

    pub(super) fn poll_market_worker(&mut self, cx: &mut Context<Self>) -> usize {
        let context_changed = self.context_panel.refresh_snapshot();
        if context_changed {
            cx.notify();
        }
        let chart_was_missing = self.chart.is_none();
        let (messages, disconnected) = self
            .market_worker
            .drain_messages_up_to(MARKET_MESSAGES_PER_FRAME);
        let applied = messages.len();
        let chart_update_received = messages.iter().any(|message| {
            matches!(
                message,
                PaneProjectionEvent::RuntimeProjection(
                    aeris_desktop::market_worker::RuntimeProjection {
                        received_unix_nanos: Some(_),
                        ..
                    }
                )
            )
        });
        for message in messages {
            self.apply_market_worker_message(message, cx);
        }
        if disconnected && !matches!(self.connection_state, Some(FeedConnectionState::Stopped)) {
            self.apply_connection_state(FeedConnectionState::Stopped, cx);
        }
        self.dispatch_recovery(cx);
        self.synchronize_runtime_studies(cx);
        self.reconcile_bridge_presentation(cx);
        if applied > 0 {
            if chart_was_missing && self.chart.is_some() {
                cx.notify();
            } else if chart_update_received && let Some(chart) = &self.chart {
                chart.update(cx, |_, chart_cx| chart_cx.notify());
            }
        }
        applied + usize::from(disconnected) + usize::from(context_changed)
    }

    /// Follows a chart change the pane's mailbox does not announce: a recovery the chart's
    /// data bridge found while applying queued data is dispatched, and the bridge state is
    /// shown, without waiting for the pane's next message.
    pub(super) fn follow_chart_bridge(&mut self, cx: &mut Context<Self>) {
        self.dispatch_recovery(cx);
        self.reconcile_bridge_presentation(cx);
    }

    fn reconcile_bridge_presentation(&mut self, cx: &mut Context<Self>) {
        let status = self.chart.as_ref().map_or_else(
            || "bridge awaiting snapshot".to_string(),
            |chart| {
                let metrics = chart.read(cx).replay_bridge_metrics();
                let reconciled =
                    reconciled_bridge_state(self.chart_state, metrics.recovery_pending);
                if reconciled != self.chart_state {
                    self.chart_state = reconciled;
                    cx.notify();
                }
                bridge_status(metrics)
            },
        );
        if self.bridge_label != status {
            self.bridge_label = status;
            cx.notify();
        }
        let loading = self.chart_state == ChartState::Loading;
        if let Some(chart) = &self.chart {
            chart.update(cx, |chart, chart_cx| {
                if chart.set_asset_loading(loading) {
                    chart_cx.notify();
                }
            });
        }
    }

    fn apply_connection_state(&mut self, state: FeedConnectionState, cx: &mut Context<Self>) {
        let state = stabilized_connection_state(self.connection_state, state);
        if state != FeedConnectionState::Streaming {
            self.provider_transport_rtt_nanos = None;
        }
        let presentation = ProviderConnectionPresentation::from_connection(state);
        let retained_market_data = self
            .chart
            .as_ref()
            .is_some_and(|chart| chart.read(cx).has_market_data());
        if let Some(chart_state) = presentation.chart_state(retained_market_data) {
            self.chart_state = chart_state;
        }
        if state == FeedConnectionState::Stopped {
            if self.chart_failure.is_none()
                || self.chart_failure == Some(ChartFailure::WorkerStopped)
            {
                self.chart_failure = Some(ChartFailure::WorkerStopped);
                Self::post_chart_failure(ChartFailure::WorkerStopped, cx);
            }
        } else if state == FeedConnectionState::Streaming
            && self.chart_failure == Some(ChartFailure::WorkerStopped)
        {
            self.clear_chart_failure(cx);
            if self.chart_state == ChartState::Error {
                self.chart_state = ChartState::Loading;
            }
        }
        self.connection_state = Some(state);
        // Depth follows the same honesty rule as the empty panel: a fresh
        // demand restarts from loading, and only a concrete stop marks the
        // book unavailable. Provider recovery itself is owned by the market runtime.
        match state {
            FeedConnectionState::Disconnected => {
                self.order_book.update(cx, |order_book, order_book_cx| {
                    order_book.set_connection_state(
                        aeris_terminal_ui::OrderBookConnectionState::Offline,
                        order_book_cx,
                    );
                });
                self.clear_chart_order_book_depth(cx);
            }
            FeedConnectionState::Discovering
            | FeedConnectionState::Authenticating
            | FeedConnectionState::Recovering => {
                self.order_book.update(cx, |order_book, order_book_cx| {
                    order_book.set_connection_state(
                        aeris_terminal_ui::OrderBookConnectionState::Recovering,
                        order_book_cx,
                    );
                });
            }
            FeedConnectionState::Streaming => {
                self.order_book.update(cx, |order_book, order_book_cx| {
                    order_book.set_connection_state(
                        aeris_terminal_ui::OrderBookConnectionState::Online,
                        order_book_cx,
                    );
                });
            }
            FeedConnectionState::Stopped => {
                self.order_book.update(cx, |order_book, order_book_cx| {
                    order_book.mark_unavailable(order_book_cx);
                });
                self.clear_chart_order_book_depth(cx);
            }
        }
        cx.notify();
    }

    pub(super) fn apply_theme(&mut self, theme: &AerisTheme, cx: &mut Context<Self>) {
        self.order_book.update(cx, |order_book, order_book_cx| {
            order_book.set_theme(*theme, order_book_cx);
        });
        if let Some(chart) = &self.chart {
            chart.update(cx, |chart, chart_cx| {
                chart.set_theme(*theme);
                chart_cx.notify();
            });
        }
        if let Some(editor) = &self.study_editor {
            let eq = editor.strategy_equity_chart.clone();
            let dd = editor.strategy_drawdown_chart.clone();
            eq.update(cx, |chart, chart_cx| {
                chart.set_theme(*theme);
                chart_cx.notify();
            });
            dd.update(cx, |chart, chart_cx| {
                chart.set_theme(*theme);
                chart_cx.notify();
            });
        }
        self.theme = *theme;
        cx.notify();
    }

    pub(super) fn apply_indicator_chrome_preferences(
        &mut self,
        names: bool,
        values: bool,
        price_lines: bool,
        cx: &mut Context<Self>,
    ) {
        self.chart_chrome.indicator_name_labels_visible = names;
        self.chart_chrome.indicator_value_labels_visible = values;
        self.chart_chrome.indicator_price_lines_visible = price_lines;
        if let Some(chart) = &self.chart {
            chart.update(cx, |chart, chart_cx| {
                chart.apply_indicator_chrome_preferences(names, values, price_lines);
                chart_cx.notify();
            });
        }
    }

    fn apply_chart_chrome_to_chart(&self, chart: &Entity<AerisChartView>, cx: &mut Context<Self>) {
        chart.update(cx, |chart, _| {
            chart.apply_indicator_chrome_preferences(
                self.chart_chrome.indicator_name_labels_visible,
                self.chart_chrome.indicator_value_labels_visible,
                self.chart_chrome.indicator_price_lines_visible,
            );
            chart.set_chart_type(self.chart_chrome.chart_type);
            chart.set_drawings_hidden(!self.chart_chrome.drawings.shown());
            // A false result means unchanged or no target series on an empty chart,
            // not a failed settings write; retained precision remains authoritative.
            chart.apply_price_axis_menu_action(
                0,
                false,
                PriceAxisMenuAction::SetPrecision(self.retained_chart_presentation.price_precision),
            );
        });
    }

    fn retain_chart_presentation(&mut self, cx: &App) {
        if let Some(chart) = &self.chart
            && chart.read(cx).has_market_data()
        {
            self.studies
                .retain_visibility(|study_id| chart.read(cx).study_visible(study_id.get()));
            self.retained_chart_presentation.indicators = chart.read(cx).indicator_states();
            self.retained_chart_presentation.price_precision =
                chart.read(cx).selected_price_precision();
            self.capture_outgoing_drawings(cx);
            self.retained_chart_presentation.chart_state = self.workspace_chart_state(cx);
        }
    }

    fn publish_layout_drawings(
        &mut self,
        pane_id: u64,
        layout: &mut LayoutDrawings,
        cx: &App,
    ) -> bool {
        let chart = self.chart.as_ref().map(|chart| chart.read(cx));
        self.retained_chart_presentation
            .drawings
            .publish(pane_id, chart, layout)
            .unwrap_or_else(|error| {
                diagnostic!("Aeris drawings could not be saved to the layout: {error}");
                false
            })
    }

    fn import_layout_drawings(
        &mut self,
        pane_id: u64,
        layout: &LayoutDrawings,
        cx: &mut Context<Self>,
    ) {
        let Some(chart) = self.chart.clone() else {
            return;
        };
        let drawings = &mut self.retained_chart_presentation.drawings;
        let imported = chart.update(cx, |chart, chart_cx| {
            let imported = drawings.import(pane_id, chart, layout);
            if !matches!(imported, Ok(false)) {
                chart_cx.notify();
            }
            imported
        });
        match imported {
            Ok(false) => return,
            Ok(true) => {}
            Err(error) => diagnostic!("Aeris layout drawings could not be shown: {error}"),
        }
        cx.notify();
    }

    /// Adopts `layout` as the drawing set the chart already shows.
    pub(super) fn rebind_layout_drawings(&mut self, pane_id: u64, layout: &LayoutDrawings) {
        self.retained_chart_presentation
            .drawings
            .rebind(pane_id, layout);
    }

    /// Keeps the chart's unpublished drawing edits for the next sync before it is replaced.
    fn capture_outgoing_drawings(&mut self, cx: &App) {
        let Some(chart) = &self.chart else {
            return;
        };
        if let Err(error) = self
            .retained_chart_presentation
            .drawings
            .capture_outgoing(chart.read(cx))
        {
            diagnostic!("Aeris drawings could not be serialized: {error}");
        }
    }

    fn apply_retained_indicators_to_chart(
        &self,
        chart: &Entity<AerisChartView>,
        cx: &mut Context<Self>,
    ) {
        if self.retained_chart_presentation.indicators.is_empty() {
            return;
        }
        let states = self.retained_chart_presentation.indicators.clone();
        let result = chart.update(cx, |chart, _| chart.restore_indicator_states(&states));
        if let Err(error) = result {
            diagnostic!("Aeris chart indicators could not be restored: {error}");
        }
    }

    pub(super) fn chart_type(&self, cx: &App) -> ChartType {
        self.chart
            .as_ref()
            .map_or(self.chart_chrome.chart_type, |chart| {
                chart.read(cx).chart_type()
            })
    }

    pub(super) fn chart_appearance(&self, cx: &App) -> Option<ChartAppearanceSettings> {
        self.chart
            .as_ref()
            .map(|chart| chart.read(cx).appearance_settings())
    }

    pub(super) fn chart_theme_defaults(&self, cx: &App) -> Option<ChartThemeDefaults> {
        self.chart
            .as_ref()
            .map(|chart| chart.read(cx).theme_defaults())
    }

    pub(super) fn chart_axis_appearance(&self, cx: &App) -> Option<ChartAxisAppearance> {
        self.chart
            .as_ref()
            .map(|chart| chart.read(cx).axis_appearance())
    }

    pub(super) fn chart_series_colors(&self, cx: &App) -> Option<ChartSeriesColors> {
        self.chart
            .as_ref()
            .and_then(|chart| chart.read(cx).series_colors())
    }

    pub(super) fn chart_crosshair_mode(&self, cx: &App) -> Option<u8> {
        self.chart
            .as_ref()
            .map(|chart| chart.read(cx).crosshair_mode())
    }

    pub(super) fn chart_legend_options(&self, cx: &App) -> Option<ChartLegendOptions> {
        self.chart
            .as_ref()
            .map(|chart| chart.read(cx).legend_options())
    }

    pub(super) fn chart_order_flow_settings(&self, cx: &App) -> Option<OrderFlowSettings> {
        self.chart
            .as_ref()
            .map(|chart| chart.read(cx).order_flow_settings())
    }

    pub(super) fn chart_tpo_settings(&self, cx: &App) -> Option<TpoSettings> {
        self.chart
            .as_ref()
            .map(|chart| chart.read(cx).tpo_settings())
    }

    /// Hands the TPO chart type's settings to the chart; every choice the settings panel offers
    /// is inside the range the chart accepts. A TPO chart then loads bars of the new period.
    pub(super) fn set_chart_tpo_settings(&mut self, settings: TpoSettings, cx: &mut Context<Self>) {
        if self.store_chart_tpo_settings(settings, cx) {
            self.sync_tpo_interval(cx);
        }
    }

    fn store_chart_tpo_settings(&mut self, settings: TpoSettings, cx: &mut Context<Self>) -> bool {
        let Some(chart) = &self.chart else {
            return false;
        };
        let changed = chart.update(cx, |chart, chart_cx| {
            let changed = chart.set_tpo_settings(settings);
            if changed {
                chart_cx.notify();
            }
            changed
        });
        if changed {
            self.persistence.mark_dirty();
        }
        changed
    }

    /// A TPO chart's bars are its letter period: one bar is one TPO period, so a single history
    /// load covers weeks of sessions instead of the one day a one-minute chart holds. Selects
    /// the period's timeframe (or the provider's nearest) when the chart shows another.
    fn sync_tpo_interval(&mut self, cx: &mut Context<Self>) {
        if self.chart_type(cx) != ChartType::Tpo || self.product.is_none() {
            return;
        }
        let Some(settings) = self.chart_tpo_settings(cx) else {
            return;
        };
        let Some(interval) = tpo_period_interval(
            settings.period_minutes,
            super::provider_intervals(self.provider),
        ) else {
            return;
        };
        let pending = self.chart_pane_controller.pending_interval();
        if pending.unwrap_or(self.interval) != interval {
            self.select_interval(interval, cx);
        }
    }

    /// On a TPO chart a timeframe choice is a TPO period choice: the period follows the
    /// timeframe, snapped to the periods a TPO offers, and the chart loads that period's bars.
    fn tpo_interval_for_selection(
        &mut self,
        interval: ChartInterval,
        cx: &mut Context<Self>,
    ) -> ChartInterval {
        if self.chart_type(cx) != ChartType::Tpo {
            return interval;
        }
        let (Some(settings), Some(minutes)) =
            (self.chart_tpo_settings(cx), tpo_period_minutes(interval))
        else {
            return interval;
        };
        let offered = super::provider_intervals(self.provider);
        let Some(target) = tpo_period_interval(minutes, offered) else {
            return interval;
        };
        // The chart already loads this period's bars: keep a saved period such as 10 minutes.
        if tpo_period_interval(settings.period_minutes, offered) == Some(target) {
            return target;
        }
        if let Some(period_minutes) = tpo_period_minutes(target) {
            self.store_chart_tpo_settings(
                TpoSettings {
                    period_minutes,
                    ..settings
                },
                cx,
            );
        }
        target
    }

    pub(super) const fn chart_trading_visibility(&self) -> ChartTradingVisibilitySettings {
        self.chart_trading_visibility
    }

    pub(super) fn set_chart_trading_visibility(
        &mut self,
        visibility: ChartTradingVisibilitySettings,
        cx: &mut Context<Self>,
    ) {
        if self.chart_trading_visibility == visibility {
            return;
        }
        let visibility_changed = self.chart_trading_visibility.show_order_management_lines
            != visibility.show_order_management_lines
            || self.chart_trading_visibility.show_execution_marks
                != visibility.show_execution_marks;
        let extension_changed = self.chart_trading_visibility.extend_order_lines_left
            != visibility.extend_order_lines_left;
        self.chart_trading_visibility = visibility;
        if let Some(chart) = &self.chart {
            if visibility_changed {
                let current = chart.read(cx).trading_snapshot();
                let filtered =
                    workspace_layout::apply_chart_trading_visibility(current, visibility);
                chart.update(cx, |chart, chart_cx| {
                    if chart.set_trading_snapshot(filtered).is_ok() {
                        chart_cx.notify();
                    }
                });
            }
            if extension_changed {
                chart.update(cx, |chart, chart_cx| {
                    match chart.set_order_lines_extend_left(visibility.extend_order_lines_left) {
                        Ok(true) => chart_cx.notify(),
                        Ok(false) => {}
                        Err(error) => {
                            diagnostic!(
                                "Aeris chart order-line extension could not be applied: {error}"
                            );
                        }
                    }
                });
            }
        }
        // The chart is rebuilt from the store's current view when visibility changes.
        self.persistence.mark_dirty();
        cx.notify();
    }

    /// The indicator menu's addable rows for the current search, in display order.
    pub(super) fn indicator_menu_entries(&self, cx: &App) -> Vec<IndicatorMenuEntry> {
        let query = self.indicator_input.read(cx).value().to_string();
        let query_key = chart_chrome::indicator_search_key(&query);
        let trades = super::provider_trades_available(self.provider);
        let order_flow = self
            .chart
            .is_some()
            .then_some(OrderFlowMenuStudy::ALL)
            .into_iter()
            .flatten()
            .filter(|study| trades || !study.needs_trades())
            .filter(|study| chart_chrome::indicator_search_key(study.label()).contains(&query_key))
            .map(IndicatorMenuEntry::OrderFlow);
        let indicators = chart_chrome::filter_indicator_specs(&query)
            .into_iter()
            .map(IndicatorMenuEntry::Indicator);
        let builtins = BuiltinIndicator::ALL
            .into_iter()
            .filter(|indicator| {
                [
                    indicator.identifier(),
                    indicator.label(),
                    indicator.parameters(),
                ]
                .into_iter()
                .any(|value| chart_chrome::indicator_search_key(value).contains(&query_key))
            })
            .map(IndicatorMenuEntry::Builtin);
        let user_scripts = aeris_platform_runtime::active_data_root()
            .ok()
            .into_iter()
            .flat_map(|root| {
                super::study_editor_store::StudyProjectStore::new(root.path()).list_menu_scripts()
            })
            .filter(|manifest| {
                chart_chrome::indicator_search_key(&manifest.name).contains(&query_key)
                    || chart_chrome::indicator_search_key(&manifest.identifier).contains(&query_key)
                    || manifest.short_title.as_deref().is_some_and(|st| {
                        chart_chrome::indicator_search_key(st).contains(&query_key)
                    })
            })
            .map(|manifest| IndicatorMenuEntry::UserScript {
                identifier: manifest.identifier,
                name: manifest.name,
                favorite: manifest.favorite,
            });
        let favorites = self.chart_chrome.indicator_favorites;
        let mut entries: Vec<IndicatorMenuEntry> = user_scripts
            .chain(order_flow)
            .chain(indicators)
            .chain(builtins)
            .collect();
        entries.sort_by_key(|entry| entry.group(favorites));
        entries
    }

    pub(super) fn add_indicator_menu_entry(
        &mut self,
        entry: IndicatorMenuEntry,
        cx: &mut Context<Self>,
    ) -> bool {
        match entry {
            IndicatorMenuEntry::OrderFlow(study) => self.add_order_flow_study(study, cx),
            IndicatorMenuEntry::Indicator(spec) => {
                self.add_indicator(super::native_indicator(spec.kind), cx)
            }
            IndicatorMenuEntry::Builtin(indicator) => {
                self.add_indicator(ChartIndicator::Builtin(indicator), cx)
            }
            IndicatorMenuEntry::UserScript { identifier, .. } => {
                self.add_user_script_from_menu(&identifier, cx)
            }
        }
    }

    pub(super) fn toggle_user_script_favorite(identifier: &str, cx: &mut Context<Self>) {
        if let Ok(root) = aeris_platform_runtime::active_data_root() {
            let store = super::study_editor_store::StudyProjectStore::new(root.path());
            drop(store.toggle_favorite(identifier));
            cx.notify();
        }
    }

    fn add_user_script_from_menu(&mut self, identifier: &str, cx: &mut Context<Self>) -> bool {
        let Ok(root) = aeris_platform_runtime::active_data_root() else {
            return false;
        };
        let store = super::study_editor_store::StudyProjectStore::new(root.path());
        let (library, _) = store.load_library();
        let Some(project) = library.get(identifier) else {
            return false;
        };
        let source = project.source.clone();
        let revision = project.manifest.implementation_revision;
        let spec =
            super::study_editor_store::parse_study_source_spec(&source, &project.manifest.name);
        let source_sha = super::study_editor_store::source_sha256_hex(&source);
        let telemetry_sink = self.study_editor.as_ref().and_then(|ed| {
            (ed.selected_id.as_deref() == Some(identifier)).then(|| ed.telemetry_sink.clone())
        });

        if project.manifest.last_good_source_sha256.as_deref() == Some(source_sha.as_str())
            && let Ok(Some(wasm_bytes)) = store.load_last_good_wasm(identifier)
            && let Ok(compiled) = aeris_study_sdk::wasm_runtime::CompiledWasmStudy::from_bytes(
                &wasm_bytes,
                aeris_study_sdk::sandbox::StudySandboxLimits::default(),
            )
        {
            self.attach_compiled_wasm_study_to_chart(
                identifier,
                revision,
                &spec,
                compiled,
                telemetry_sink,
                cx,
            );
            return true;
        }

        let id_owned = identifier.to_string();
        let store_bg = store;
        cx.spawn(async move |surface, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    super::study_editor_store::compile_study_source_to_wasm_with_store(
                        &source,
                        Some(&store_bg),
                    )
                })
                .await;
            drop(surface.update(cx, |app, app_cx| {
                if let Ok(artifact) = result {
                    if let Ok(root) = aeris_platform_runtime::active_data_root() {
                        let st = super::study_editor_store::StudyProjectStore::new(root.path());
                        drop(st.save_last_good_wasm(
                            &id_owned,
                            &artifact.source_sha256,
                            &artifact.toolchain_identity,
                            &artifact.wasm_bytes,
                        ));
                    }
                    app.attach_compiled_wasm_study_to_chart(
                        &id_owned,
                        revision,
                        &spec,
                        artifact.compiled,
                        telemetry_sink,
                        app_cx,
                    );
                } else {
                    Self::post_indicator_failure(
                        "user_script",
                        "Script build required",
                        "Script needs a valid build before applying; open in Study Editor to inspect diagnostics.",
                        app_cx,
                    );
                }
            }));
        })
        .detach();
        true
    }

    /// Adds a tape-derived order-flow indicator through the order-flow settings owner.
    pub(super) fn add_order_flow_study(
        &mut self,
        study: OrderFlowMenuStudy,
        cx: &mut Context<Self>,
    ) -> bool {
        if study.needs_trades() && !super::provider_trades_available(self.provider) {
            return false;
        }
        let Some(mut settings) = self.chart_order_flow_settings(cx) else {
            return false;
        };
        match study {
            OrderFlowMenuStudy::CumulativeDelta => settings.show_cumulative_delta = true,
            OrderFlowMenuStudy::Delta => settings.show_delta_histogram = true,
            OrderFlowMenuStudy::BigTrades => {
                settings.big_trades = Some(BigTradesSettings {
                    visible: true,
                    ..settings.big_trades.unwrap_or_default()
                });
            }
            OrderFlowMenuStudy::OrderBookDepth => {
                settings.order_book_depth = Some(OrderBookDepthSettings {
                    visible: true,
                    ..settings.order_book_depth.unwrap_or_default()
                });
            }
            OrderFlowMenuStudy::DepthHeatmap => {
                settings.depth_heatmap = Some(DepthHeatmapSettings { visible: true });
            }
            OrderFlowMenuStudy::OpenInterest => {
                settings.open_interest = Some(OpenInterestSettings {
                    visible: true,
                    ..settings.open_interest.unwrap_or_default()
                });
            }
            OrderFlowMenuStudy::Liquidations => {
                settings.liquidations = Some(LiquidationsSettings {
                    visible: true,
                    ..settings.liquidations.unwrap_or_default()
                });
            }
        }
        self.set_chart_order_flow_settings(settings, cx);
        true
    }

    /// Follows order-flow settings the chart now holds: persists them and feeds the tape and
    /// order book the indicators they show.
    pub(super) fn order_flow_settings_applied(&mut self, cx: &mut Context<Self>) {
        Self::clear_indicator_failure("order_flow", cx);
        self.retained_chart_presentation.rejected_saved.order_flow = false;
        self.persistence.mark_dirty();
        if self.order_flow.tape().is_some() {
            self.apply_trade_tape_to_chart(TapeApply::Reset, cx);
        }
        self.sync_order_book_demand(cx);
        self.apply_order_book_to_chart(cx);
        self.sync_open_interest(cx);
        self.sync_liquidations(cx);
        cx.notify();
    }

    /// Starts, updates, or cancels the pane's bounded background Open Interest refresh loop so
    /// the sub-pane stays synced across symbol switches, timeframe changes, and live updates.
    #[allow(clippy::too_many_lines)]
    pub(super) fn sync_open_interest(&mut self, cx: &mut Context<Self>) {
        const REFRESH_INTERVAL: Duration = Duration::from_secs(30);
        let active_study_needs_oi = aeris_platform_runtime::active_data_root().is_ok_and(|root| {
            let store = super::study_editor_store::StudyProjectStore::new(root.path());
            let (library, _) = store.load_library();
            self.studies.active().iter().any(|active| {
                library.get(&active.persisted.identifier).is_some_and(|p| {
                    super::study_editor_store::parse_study_source_spec(&p.source, &p.manifest.name)
                        .requires_open_interest
                })
            })
        });
        let enabled = self
            .chart
            .as_ref()
            .is_some_and(|chart| chart.read(cx).order_flow_settings().open_interest.is_some())
            || active_study_needs_oi;
        let Some(product) = self.product.clone().filter(|_| enabled) else {
            self.open_interest_refresh.cancel();
            return;
        };
        let market = self.lifecycle.market().clone();
        if !market.supports_open_interest(&product.provider) {
            self.open_interest_refresh.cancel();
            if let Some(chart) = &self.chart {
                chart.update(cx, |chart, chart_cx| {
                    if chart.clear_open_interest() {
                        chart_cx.notify();
                    }
                });
            }
            return;
        }
        let interval = self.interval;
        let key = (
            product.provider.clone(),
            product.instrument_id.clone(),
            interval,
        );
        if self.open_interest_refresh.active_key.as_ref() == Some(&key) {
            return;
        }
        self.open_interest_refresh.cancel();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let loop_stop = Arc::clone(&stop);
        let task = cx.spawn(async move |this, cx| {
            loop {
                if loop_stop.load(std::sync::atomic::Ordering::Acquire) {
                    break;
                }
                let fetch_market = market.clone();
                let fetch_product = product.clone();
                let fetch_stop = Arc::clone(&loop_stop);
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        fetch_market.fetch_open_interest(
                            &fetch_product,
                            interval,
                            aeris_market_runtime::MAXIMUM_OPEN_INTEREST_POINTS,
                            &fetch_stop,
                        )
                    })
                    .await;
                if loop_stop.load(std::sync::atomic::Ordering::Acquire) {
                    break;
                }
                if let Ok(samples) = result {
                    let points: Vec<aeris_chart_integration::ChartOpenInterestBar> = samples
                        .into_iter()
                        .map(|sample| aeris_chart_integration::ChartOpenInterestBar {
                            timestamp_unix_nanos: sample.timestamp_unix_nanos,
                            open: None,
                            high: sample.high_contracts,
                            low: sample.low_contracts,
                            close: sample.contracts,
                        })
                        .collect();
                    let still_open = this.update(cx, |surface, surface_cx| {
                        let Some(chart) = surface.chart.clone() else {
                            return false;
                        };
                        let still_same = surface.product.as_ref().is_some_and(|current| {
                            current.provider == product.provider
                                && current.instrument_id == product.instrument_id
                                && surface.interval == interval
                        });
                        if !still_same {
                            return false;
                        }
                        chart.update(surface_cx, |chart, chart_cx| {
                            if chart.apply_open_interest(&points) {
                                chart_cx.notify();
                            }
                        });
                        true
                    });
                    if !matches!(still_open, Ok(true)) {
                        break;
                    }
                }
                cx.background_executor().timer(REFRESH_INTERVAL).await;
            }
        });
        self.open_interest_refresh.active_key = Some(key);
        self.open_interest_refresh.stop = Some(stop);
        self.open_interest_refresh.task = Some(task);
    }

    /// Starts, updates, or cancels the pane's bounded background Liquidations refresh loop so the
    /// sub-pane stays synced across symbol switches, timeframe changes, and live exchange updates.
    pub(super) fn sync_liquidations(&mut self, cx: &mut Context<Self>) {
        const REFRESH_INTERVAL: Duration = Duration::from_secs(5);
        let enabled = self
            .chart
            .as_ref()
            .is_some_and(|chart| chart.read(cx).order_flow_settings().liquidations.is_some());
        let Some(product) = self.product.clone().filter(|_| enabled) else {
            self.liquidations_refresh.cancel();
            return;
        };
        let market = self.lifecycle.market().clone();
        if !market.supports_liquidations(&product.provider) {
            self.liquidations_refresh.cancel();
            if let Some(chart) = &self.chart {
                chart.update(cx, |chart, chart_cx| {
                    if chart.clear_liquidations() {
                        chart_cx.notify();
                    }
                });
            }
            return;
        }
        let interval = self.interval;
        let key = (
            product.provider.clone(),
            product.instrument_id.clone(),
            interval,
        );
        if self.liquidations_refresh.active_key.as_ref() == Some(&key) {
            return;
        }
        self.liquidations_refresh.cancel();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let loop_stop = Arc::clone(&stop);
        let task = cx.spawn(async move |this, cx| {
            loop {
                if loop_stop.load(std::sync::atomic::Ordering::Acquire) {
                    break;
                }
                let fetch_market = market.clone();
                let fetch_product = product.clone();
                let fetch_stop = Arc::clone(&loop_stop);
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        fetch_market.fetch_liquidations(
                            &fetch_product,
                            interval,
                            aeris_market_runtime::MAXIMUM_LIQUIDATION_POINTS,
                            &fetch_stop,
                        )
                    })
                    .await;
                if loop_stop.load(std::sync::atomic::Ordering::Acquire) {
                    break;
                }
                if let Ok(samples) = result {
                    let points: Vec<aeris_chart_integration::ChartLiquidationSample> = samples
                        .into_iter()
                        .map(|sample| aeris_chart_integration::ChartLiquidationSample {
                            timestamp_unix_nanos: sample.timestamp_unix_nanos,
                            long_usd: sample.long_usd,
                            short_usd: sample.short_usd,
                            long_contracts: sample.long_contracts,
                            short_contracts: sample.short_contracts,
                        })
                        .collect();
                    let still_open = this.update(cx, |surface, surface_cx| {
                        let Some(chart) = surface.chart.clone() else {
                            return false;
                        };
                        let still_same = surface.product.as_ref().is_some_and(|current| {
                            current.provider == product.provider
                                && current.instrument_id == product.instrument_id
                                && surface.interval == interval
                        });
                        if !still_same {
                            return false;
                        }
                        chart.update(surface_cx, |chart, chart_cx| {
                            if chart.apply_liquidations(&points) {
                                chart_cx.notify();
                            }
                        });
                        true
                    });
                    if !matches!(still_open, Ok(true)) {
                        break;
                    }
                }
                cx.background_executor().timer(REFRESH_INTERVAL).await;
            }
        });
        self.liquidations_refresh.active_key = Some(key);
        self.liquidations_refresh.stop = Some(stop);
        self.liquidations_refresh.task = Some(task);
    }

    /// Applies `settings` through the chart, returning whether the chart holds them now.
    pub(super) fn set_chart_order_flow_settings(
        &mut self,
        settings: OrderFlowSettings,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(chart) = &self.chart else {
            return false;
        };
        match chart.update(cx, |chart, chart_cx| {
            let changed = chart.edit_order_flow_settings(settings)?;
            if changed {
                chart_cx.notify();
            }
            Ok::<_, aeris_chart_integration::InvalidOrderFlowSettings>(changed)
        }) {
            Ok(true) => {
                self.order_flow_settings_applied(cx);
                true
            }
            Ok(false) => true,
            Err(_) => {
                Self::post_indicator_failure(
                    "order_flow",
                    tr!(workspace::ORDER_FLOW_UNAVAILABLE),
                    tr!(workspace::ORDER_FLOW_SETTINGS_FAILED),
                    cx,
                );
                false
            }
        }
    }

    pub(super) fn cycle_time_sales_side_filter(&mut self, cx: &mut Context<Self>) {
        self.order_flow.cycle_time_sales_side();
        cx.notify();
    }

    pub(super) fn cycle_time_sales_size_filter(&mut self, cx: &mut Context<Self>) {
        self.order_flow.cycle_time_sales_size();
        cx.notify();
    }

    pub(super) fn cycle_time_sales_price_filter(&mut self, cx: &mut Context<Self>) {
        self.order_flow.cycle_time_sales_price_range();
        cx.notify();
    }

    pub(super) fn reset_time_sales_filter(&mut self, cx: &mut Context<Self>) {
        if self.order_flow.reset_time_sales_filter() {
            cx.notify();
        }
    }

    pub(super) fn suspend_chart_pointer(&mut self, cx: &mut Context<Self>) {
        if let Some(chart) = &self.chart {
            chart.update(cx, |chart, _| chart.suspend_pointer_interaction());
        }
    }

    pub(super) fn resume_chart_pointer(&mut self, cx: &mut Context<Self>) {
        if let Some(chart) = &self.chart {
            chart.update(cx, |chart, _| chart.resume_pointer_interaction());
        }
    }

    pub(super) fn set_chart_appearance(
        &mut self,
        appearance: &ChartAppearanceSettings,
        cx: &mut Context<Self>,
    ) {
        let Some(chart) = &self.chart else {
            return;
        };
        if chart.update(cx, |chart, chart_cx| {
            let changed = chart.set_appearance_settings(appearance);
            if changed {
                chart_cx.notify();
            }
            changed
        }) {
            self.retained_chart_presentation.rejected_saved.appearance = false;
            self.persistence.mark_dirty();
            cx.notify();
        }
    }

    pub(super) fn set_chart_canvas_appearance(
        &mut self,
        appearance: &ChartAppearanceSettings,
        cx: &mut Context<Self>,
    ) {
        let Some(chart) = &self.chart else {
            return;
        };
        if chart.update(cx, |chart, chart_cx| {
            let changed = chart.set_canvas_appearance_settings(appearance);
            if changed {
                chart_cx.notify();
            }
            changed
        }) {
            self.retained_chart_presentation.rejected_saved.appearance = false;
            self.persistence.mark_dirty();
            cx.notify();
        }
    }

    pub(super) fn set_chart_axis_appearance(
        &mut self,
        axis: &ChartAxisAppearance,
        cx: &mut Context<Self>,
    ) {
        let Some(chart) = &self.chart else {
            return;
        };
        if chart.update(cx, |chart, chart_cx| {
            let changed = chart.set_axis_appearance(axis);
            if changed {
                chart_cx.notify();
            }
            changed
        }) {
            self.persistence.mark_dirty();
            cx.notify();
        }
    }

    pub(super) fn set_chart_series_appearance(
        &mut self,
        appearance: &ChartAppearanceSettings,
        cx: &mut Context<Self>,
    ) {
        let Some(chart) = &self.chart else {
            return;
        };
        if chart.update(cx, |chart, chart_cx| {
            let changed = chart.set_series_appearance_settings(appearance);
            if changed {
                chart_cx.notify();
            }
            changed
        }) {
            self.retained_chart_presentation.rejected_saved.appearance = false;
            self.persistence.mark_dirty();
            cx.notify();
        }
    }

    pub(super) fn reset_chart_appearance(&mut self, cx: &mut Context<Self>) {
        let Some(chart) = &self.chart else {
            return;
        };
        chart.update(cx, |chart, chart_cx| {
            chart.reset_appearance_settings();
            chart_cx.notify();
        });
        self.retained_chart_presentation.rejected_saved.appearance = false;
        self.persistence.mark_dirty();
        cx.notify();
    }

    pub(super) fn set_chart_crosshair_mode(&mut self, mode: u8, cx: &mut Context<Self>) {
        let Some(chart) = &self.chart else {
            return;
        };
        if chart.update(cx, |chart, chart_cx| {
            let changed = chart.set_crosshair_mode(mode);
            if changed {
                chart_cx.notify();
            }
            changed
        }) {
            self.persistence.mark_dirty();
            cx.notify();
        }
    }

    pub(super) fn set_chart_legend_options(
        &mut self,
        options: ChartLegendOptions,
        cx: &mut Context<Self>,
    ) {
        let Some(chart) = &self.chart else {
            return;
        };
        if chart.update(cx, |chart, chart_cx| {
            let changed = chart.set_legend_options(options);
            if changed {
                chart_cx.notify();
            }
            changed
        }) {
            self.persistence.mark_dirty();
            cx.notify();
        }
    }

    fn apply_trade_tape_to_chart(&mut self, apply: TapeApply, cx: &mut Context<Self>) {
        // A pending chart replacement keeps the retained tape; installing the
        // new chart projects the whole retained window as a covering reset.
        if self.chart_pane_controller.chart_needs_replacement() {
            return;
        }
        let Some((trades, change)) = self.order_flow.chart_trades(apply) else {
            return;
        };
        let (Some(chart), Some(product), Some(tape)) = (
            self.chart.as_ref(),
            self.product.as_ref(),
            self.order_flow.tape(),
        ) else {
            return;
        };
        let price_divisor = 10_f64.powi(i32::from(tape.price_scale));
        // Footprint rows are keyed by the instrument's price increment. Without a
        // provider-published increment the chart stays on candles; none is guessed.
        let tick_size = product
            .price_increment
            .and_then(|increment| {
                num_traits::ToPrimitive::to_f64(&increment)
                    .map(|increment| increment / price_divisor)
            })
            .filter(|tick| tick.is_finite() && *tick > 0.0);
        let identity = product.instrument_id.clone();
        let aggregation = order_flow_aggregation(self.interval);
        let provider_generation = tape.provider_generation;
        let Some(tick_size) = tick_size else {
            // A chart that draws nothing from the tape loses nothing without an increment;
            // a fresh pane's provisional descriptor reaches here before its verified terms.
            let shows_order_flow = chart.update(cx, |chart, chart_cx| {
                chart.clear_order_flow_trades();
                chart_cx.notify();
                chart.order_flow_presentation_requested()
            });
            if shows_order_flow {
                Self::post_indicator_failure(
                    "order_flow",
                    tr!(workspace::ORDER_FLOW_UNAVAILABLE),
                    tr!(workspace::FOOTPRINT_NEEDS_INCREMENT),
                    cx,
                );
            } else {
                Self::clear_indicator_failure("order_flow", cx);
            }
            return;
        };
        let result = chart.update(cx, |chart, chart_cx| {
            let result = chart.apply_order_flow_trades(
                &identity,
                provider_generation,
                aggregation,
                tick_size,
                &trades,
                change,
            );
            if result.is_ok() {
                chart_cx.notify();
            }
            result
        });
        match result {
            Ok(()) => Self::clear_indicator_failure("order_flow", cx),
            // A tick-size correction tears the chart's window down; adopting
            // the verified terms redraws the retained tape as a covering window.
            Err(OrderFlowApplyError::AwaitingCoveringWindow) => {
                diagnostic!(
                    "Aeris pane order-flow append awaited a covering window; the next reset restores it"
                );
            }
            Err(OrderFlowApplyError::Failed(error)) => {
                diagnostic!("Aeris pane order-flow tape could not be applied: {error}");
                Self::post_indicator_failure(
                    "order_flow",
                    tr!(workspace::ORDER_FLOW_UNAVAILABLE),
                    tr!(workspace::TRADE_TAPE_APPLY_FAILED),
                    cx,
                );
            }
        }
    }

    pub(super) fn set_chart_type(&mut self, chart_type: ChartType, cx: &mut Context<Self>) {
        if !super::provider_chart_types(self.provider).contains(&chart_type) {
            Self::post_indicator_failure(
                "chart_type",
                tr!(workspace::CHART_SETTINGS_UNAVAILABLE),
                tr!(workspace::CHART_TYPE_NEEDS_TRADES),
                cx,
            );
            return;
        }
        Self::clear_indicator_failure("chart_type", cx);
        self.chart_chrome.chart_type = chart_type;
        if let Some(chart) = &self.chart {
            chart.update(cx, |chart, chart_cx| {
                chart.set_chart_type(chart_type);
                chart_cx.notify();
            });
        }
        if self.order_flow.tape().is_some() {
            self.apply_trade_tape_to_chart(TapeApply::Reset, cx);
        }
        self.sync_tpo_interval(cx);
        Self::emit_chart_chrome_changed(cx);
        cx.notify();
    }

    /// Pane-local durable chrome (chart type, symbol search) changed; the window folds the
    /// change into its one workspace save.
    fn emit_chart_chrome_changed(cx: &mut Context<Self>) {
        cx.emit(ChartChromeChangedEvent);
    }

    fn refresh_instrument_listing(&mut self, cx: &mut Context<Self>) {
        let query = self.symbol_entry.query(cx);
        if !instrument_listing_refresh_needed(
            self.symbol_entry.browser(),
            self.market_state.symbol_selection_pending,
            &query,
        ) {
            return;
        }
        // The search path posts its own keyed failure notice.
        self.search_symbol_query(&query, cx);
    }

    fn post_symbol_search_notice(detail: &'static str, cx: &mut Context<Self>) {
        cx.emit(PaneNoticeEvent::Post(notification_center::UserNotice {
            key: notification_center::NoticeKey {
                scope: cx.entity_id().as_u64(),
                kind: "symbol_search",
            },
            severity: notification_center::NoticeSeverity::Error,
            tone: notification_center::NoticeTone::Loss,
            source: notification_center::NoticeSource::Pane(cx.entity_id().as_u64()),
            title: tr!(workspace::SYMBOL_SEARCH_UNAVAILABLE),
            detail: detail.into(),
            action: None,
            lifetime: notification_center::NoticeLifetime::UntilCleared,
        }));
    }

    fn post_symbol_selection_notice(provider: ProviderId, detail: &str, cx: &mut Context<Self>) {
        cx.emit(PaneNoticeEvent::Post(notification_center::UserNotice {
            key: notification_center::NoticeKey {
                scope: cx.entity_id().as_u64(),
                kind: "symbol_selection",
            },
            severity: notification_center::NoticeSeverity::Warning,
            tone: notification_center::NoticeTone::Warning,
            source: notification_center::NoticeSource::Provider(provider.id()),
            title: tr!(workspace::MARKET_SELECTION_UNAVAILABLE),
            detail: detail.into(),
            action: None,
            lifetime: notification_center::NoticeLifetime::UntilCleared,
        }));
    }

    fn clear_symbol_selection_notice(cx: &mut Context<Self>) {
        cx.emit(PaneNoticeEvent::Clear(notification_center::NoticeKey {
            scope: cx.entity_id().as_u64(),
            kind: "symbol_selection",
        }));
    }

    /// Derive normal menu status from accepted browser and chart state, not a second string.
    pub(super) fn symbol_selector_status(&self) -> String {
        if self.market_state.symbol_selection_pending {
            return tr!(workspace::SELECTING_MARKET).into();
        }
        match self.symbol_entry.browser().status() {
            SymbolBrowserStatus::Searching => {
                return tr!(workspace::SEARCHING_PROVIDER_MARKETS).into();
            }
            SymbolBrowserStatus::Listed(SymbolListingSummary::Products(count)) => {
                return tr_count!(workspace::PRODUCTS_FRONT_MONTH, count);
            }
            SymbolBrowserStatus::Listed(SymbolListingSummary::Contracts(count)) => {
                return tr_count!(workspace::CONTRACTS_LISTED, count);
            }
            SymbolBrowserStatus::Listed(SymbolListingSummary::Markets(count)) => {
                return tr_count!(workspace::MATCHING_MARKETS, count);
            }
            SymbolBrowserStatus::NoMatches => return tr!(workspace::NO_MARKETS_FOUND).into(),
            SymbolBrowserStatus::Idle => {}
        }
        if self.symbol_entry.browser().covers(self.provider)
            && self.chart_state == ChartState::Ready
            && let Some(product) = self.product.as_ref()
        {
            return super::provider_ready_message(self.provider, product);
        }
        self.symbol_entry
            .browser()
            .scoped_provider()
            .and_then(super::provider_presentation)
            .map_or_else(
                || tr!(workspace::SEARCH_PROVIDER_MARKETS).into(),
                |descriptor| descriptor.search_hint.into(),
            )
    }

    /// Sends the query to every provider in scope at once; an empty query asks each for its
    /// own listing. A provider still answering an older query drops that reply.
    pub(super) fn search_symbol_query(&mut self, query: &str, cx: &mut Context<Self>) -> bool {
        let Ok(requests) = self.symbol_entry.browser_mut().begin_search(query) else {
            Self::post_symbol_search_notice(tr!(workspace::MARKET_QUERY_TOO_LONG), cx);
            cx.notify();
            return false;
        };
        let mut dispatched = false;
        for request in requests {
            dispatched |= self.dispatch_symbol_search(request, cx);
        }
        cx.notify();
        dispatched
    }

    fn dispatch_symbol_search(
        &mut self,
        request: SymbolSearchRequest,
        cx: &mut Context<Self>,
    ) -> bool {
        let search = SearchProviderInstruments {
            startup_resolve: false,
            consumer_id: 0,
            search_generation: u64::try_from(request.request_id.get()).unwrap_or(u64::MAX),
            provider: request.provider.id().to_string(),
            query: request.query,
            maximum_results: u32::try_from(self.symbol_entry.browser().maximum_results())
                .unwrap_or(u32::MAX),
            categories: self.chart_chrome.symbol_search_categories,
            exchange: request
                .exchange
                .map(|exchange| exchange.as_str().to_string()),
        };
        if self.market_worker.try_search_provider(search).is_ok() {
            return true;
        }
        // A failed contract search forgets its product, so opening it again retries.
        self.symbol_entry.browser_mut().reject_search(
            request.provider,
            request.request_id,
            SymbolSearchFailure::Failed,
        );
        Self::post_symbol_search_notice(tr!(workspace::MARKET_SEARCH_FAILED), cx);
        cx.notify();
        false
    }

    /// A provider whose catalog became ready answers the latest query, or starts the first
    /// listing when nothing was searched yet.
    fn search_ready_catalog(&mut self, provider: ProviderId, cx: &mut Context<Self>) {
        if !self.symbol_entry.browser().searched() {
            let query = self.symbol_entry.query(cx);
            self.search_symbol_query(&query, cx);
            return;
        }
        if let Some(request) = self.symbol_entry.browser_mut().retry_lane(provider) {
            self.dispatch_symbol_search(request, cx);
        }
    }

    /// Selects an opened product's nearest-expiry contract for the menu that opened it.
    /// Reports whether a selection was scheduled.
    fn select_opened_product(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(opened) = self.symbol_entry.browser_mut().take_opened_product() else {
            return false;
        };
        let target = self.symbol_entry.take_product_opening_target();
        match opened {
            OpenedProduct::Contract(selection) => self.select_instrument(selection, target, cx),
            OpenedProduct::NoContracts(product) => {
                Self::post_symbol_selection_notice(
                    product.provider,
                    &tr!(workspace::NO_PRODUCT_CONTRACTS, product = product.code),
                    cx,
                );
                false
            }
        }
    }

    /// Selects a typed symbol's exact market once every provider ahead of the first match
    /// has answered. Reports whether a selection was scheduled.
    fn resolve_pending_mnemonic(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(exact) = self.symbol_entry.pending_mnemonic_match() else {
            return false;
        };
        match exact {
            ExactSymbolMatch::Pending => false,
            ExactSymbolMatch::Missing => {
                self.symbol_entry.clear_mnemonic();
                Self::post_symbol_search_notice(tr!(workspace::NO_EXACT_MARKET), cx);
                false
            }
            ExactSymbolMatch::Found(selection) => {
                self.symbol_entry.clear_mnemonic();
                if let Some(row) = self
                    .instrument_entries(cx)
                    .iter()
                    .position(|entry| entry.action == InstrumentMenuAction::Select(selection))
                {
                    self.chrome.set_selection(row);
                }
                self.select_instrument(selection, SymbolSelectionTarget::Chart, cx)
            }
        }
    }

    pub(super) fn search_symbol_input(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(input) = self.symbol_entry.input() else {
            return false;
        };
        let query = input.read(cx).value().to_string();
        self.search_symbol_query(&query, cx)
    }

    pub(super) fn search_mnemonic_symbol(
        &mut self,
        symbol: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(input) = self.symbol_entry.input().cloned() else {
            Self::post_symbol_search_notice(tr!(workspace::MARKET_SEARCH_UNAVAILABLE), cx);
            cx.notify();
            return false;
        };
        input.update(cx, |input, input_cx| {
            input.set_value(&symbol, window, input_cx);
        });
        self.symbol_entry.await_mnemonic(symbol);
        if self.search_symbol_input(cx) {
            true
        } else {
            self.symbol_entry.clear_mnemonic();
            false
        }
    }

    pub(super) fn submit_symbol_input(&mut self, cx: &mut Context<Self>) -> bool {
        let entries = self.instrument_entries(cx);
        match symbol_submit_decision(entries.len(), self.chrome.selection()) {
            SymbolSubmitDecision::Select(index) => entries.get(index).is_some_and(|entry| {
                self.activate_instrument_entry(&entry.action, self.symbol_entry.target(), cx)
            }),
            SymbolSubmitDecision::Search => {
                self.search_symbol_input(cx);
                false
            }
        }
    }

    fn apply_catalog_event(&mut self, event: ProviderCatalogEvent, cx: &mut Context<Self>) {
        if let ProviderCatalogEvent::SelectionInstalled { instrument, .. } = &event {
            self.adopt_verified_terms(instrument, cx);
        }
        let Some(provider) = ProviderId::find(provider_catalog_event_provider(&event))
            .filter(|provider| self.symbol_entry.browser().covers(*provider))
        else {
            return;
        };
        match event {
            ProviderCatalogEvent::SearchCompleted(result) => {
                self.apply_search_completed(provider, result, cx);
            }
            ProviderCatalogEvent::SelectionInstalled {
                command_generation,
                instrument,
            } => {
                if self.symbol_entry.awaits_watchlist_install() {
                    let Some(_selection) =
                        usize_generation(command_generation).and_then(|generation| {
                            self.symbol_entry
                                .browser_mut()
                                .resolve_selection(generation)
                        })
                    else {
                        return;
                    };
                    let menu_open = self.chrome.is_overlay_open(ChromeOverlay::Instrument);
                    self.symbol_entry
                        .watchlist_instrument_installed(instrument, menu_open);
                    self.market_state.symbol_selection_pending = false;
                    Self::clear_symbol_selection_notice(cx);
                    cx.notify();
                }
            }
            ProviderCatalogEvent::CatalogReady { .. } => {
                self.search_ready_catalog(provider, cx);
            }
            ProviderCatalogEvent::CommandRejected { rejection, command } => {
                self.apply_catalog_rejection(provider, &rejection, command, cx);
            }
            // Chart surfaces never request market screens or scans; the screener owns its own
            // consumer.
            ProviderCatalogEvent::ScreenCompleted(_)
            | ProviderCatalogEvent::ScreenRejected(_)
            | ProviderCatalogEvent::ScanUpdated(_)
            | ProviderCatalogEvent::ScanRejected(_) => {
                return;
            }
        }
        cx.notify();
    }

    /// The chart's provisional descriptor has no price increment, which the
    /// footprint and order tools need; the provider's verified terms replace it.
    fn adopt_verified_terms(
        &mut self,
        instrument: &InstallProviderInstrument,
        cx: &mut Context<Self>,
    ) {
        let Some(product) = self.product.as_ref().filter(|product| {
            *product != instrument && verified_terms_supersede(product, instrument)
        }) else {
            return;
        };
        let increment_changed = product.price_increment != instrument.price_increment;
        self.product = Some(instrument.clone());
        self.descriptor =
            engine_market_worker::refreshed_descriptor(instrument, self.descriptor.take());
        self.persistence.mark_dirty();
        // Order flow is keyed by the price increment, and the runtime sends no new
        // covering window for a terms change, so the retained tape is redrawn here.
        if increment_changed && self.order_flow.tape().is_some() {
            self.apply_trade_tape_to_chart(TapeApply::Reset, cx);
        }
        if let Some(chart) = self.chart.clone() {
            self.install_trading_session_calendar(&chart, cx);
        }
    }

    fn apply_search_completed(
        &mut self,
        provider: ProviderId,
        result: ProviderInstrumentSearchResult,
        cx: &mut Context<Self>,
    ) {
        let accepted = usize_generation(result.search_generation).is_some_and(|generation| {
            self.symbol_entry
                .browser_mut()
                .apply_results(provider, generation, result.instruments)
        });
        if !accepted {
            return;
        }
        cx.emit(PaneNoticeEvent::Clear(notification_center::NoticeKey {
            scope: cx.entity_id().as_u64(),
            kind: "symbol_search",
        }));
        if self.select_opened_product(cx) || self.resolve_pending_mnemonic(cx) {
            return;
        }
        if self.chrome.overlay() == Some(ChromeOverlay::Instrument) {
            if self.chrome.list_keyboard_active() && !self.symbol_entry.query(cx).trim().is_empty()
            {
                self.chrome.set_selection(
                    first_selectable_instrument_index(&self.instrument_entries(cx)).unwrap_or(0),
                );
            } else {
                self.sync_instrument_menu_keyboard(cx);
            }
        }
    }

    fn apply_catalog_rejection(
        &mut self,
        provider: ProviderId,
        rejection: &ProviderCatalogRejected,
        command: ProviderCatalogCommand,
        cx: &mut Context<Self>,
    ) {
        let Some(generation) = usize_generation(rejection.command_generation) else {
            return;
        };
        if command == ProviderCatalogCommand::Selection {
            if !self.symbol_entry.browser_mut().reject_selection(generation) {
                return;
            }
            diagnostic!(
                "Market catalog selection rejected by {}: {:?}",
                rejection.provider,
                rejection.reason
            );
            let menu_open = self.chrome.is_overlay_open(ChromeOverlay::Instrument);
            self.symbol_entry.selection_settled(menu_open);
            self.market_state.symbol_selection_pending = false;
            let detail = catalog_rejection_message(rejection.reason, command, provider);
            Self::post_symbol_selection_notice(provider, &detail, cx);
            return;
        }
        let failure = match rejection.reason {
            // The lane already sent the search that replaced this one.
            ProviderCatalogRejectionReason::SupersededSearch => return,
            ProviderCatalogRejectionReason::DispatchUnavailable => SymbolSearchFailure::Unavailable,
            _ => SymbolSearchFailure::Failed,
        };
        if !self
            .symbol_entry
            .browser_mut()
            .reject_search(provider, generation, failure)
        {
            return;
        }
        diagnostic!(
            "Market catalog search rejected by {}: {:?}",
            rejection.provider,
            rejection.reason
        );
        // With several providers in scope a provider that cannot answer lists nothing.
        if self.symbol_entry.browser().scoped_provider().is_some() {
            Self::post_symbol_search_notice(tr!(workspace::MARKET_SEARCH_FAILED), cx);
        }
        self.resolve_pending_mnemonic(cx);
    }

    /// Whether a market is selected. The header enables the market panels on this and
    /// `toggle_side_panel` opens them on it, so the two cannot drift apart.
    pub(super) fn has_market_selection(&self) -> bool {
        self.symbol_entry.browser().selected().is_some() || self.product.is_some()
    }

    pub(super) fn toggle_side_panel(&mut self, panel: SidePanel, cx: &mut Context<Self>) {
        if panel.requires_market() && !self.has_market_selection() {
            return;
        }
        let visible = !self.chrome.side_panels().contains(panel);
        self.set_side_panel_visible(panel, visible, cx);
    }

    pub(super) fn toggle_order_book(&mut self, cx: &mut Context<Self>) {
        self.toggle_side_panel(SidePanel::OrderBook, cx);
    }

    pub(super) fn toggle_order_entry(&mut self, cx: &mut Context<Self>) {
        self.toggle_side_panel(SidePanel::OrderEntry, cx);
    }

    pub(super) fn toggle_time_sales(&mut self, cx: &mut Context<Self>) {
        self.toggle_side_panel(SidePanel::TimeSales, cx);
    }

    pub(super) fn toggle_watchlist(&mut self, cx: &mut Context<Self>) {
        self.toggle_side_panel(SidePanel::Watchlist, cx);
    }

    pub(super) fn set_side_panel_visible(
        &mut self,
        panel: SidePanel,
        visible: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.chrome.set_side_panel_visible(panel, visible) {
            return;
        }
        self.sync_order_book_demand(cx);
        self.persistence.mark_dirty();
        cx.notify();
    }

    /// How much of the book this pane's shown consumers need: a docked panel, the chart's
    /// right-edge book or its depth heatmap need depth, and the docked book's queue column
    /// also needs each price's resting orders.
    fn order_book_detail(&self, cx: &App) -> OrderBookDetail {
        let depth = self.chrome.side_panels().needs_order_book()
            || self.chart.as_ref().is_some_and(|chart| {
                let settings = chart.read(cx).order_flow_settings();
                settings.order_book_depth.is_some_and(|book| book.visible)
                    || settings
                        .depth_heatmap
                        .is_some_and(|heatmap| heatmap.visible)
            });
        if !depth {
            OrderBookDetail::Hidden
        } else if self.chrome.side_panels().contains(SidePanel::OrderBook)
            && self
                .order_book
                .read(cx)
                .columns()
                .is_visible(OrderBookColumn::Queue)
        {
            OrderBookDetail::OrderQueues
        } else {
            OrderBookDetail::Depth
        }
    }

    /// Shows or hides one docked order-book column; the queue column opens or releases
    /// the pane's order-level demand with it.
    pub(super) fn toggle_order_book_column(
        &mut self,
        column: OrderBookColumn,
        cx: &mut Context<Self>,
    ) {
        let changed = self.order_book.update(cx, |order_book, order_book_cx| {
            let before = order_book.columns();
            order_book.toggle_column(column, order_book_cx);
            order_book.columns() != before
        });
        if changed {
            self.persistence.mark_dirty();
        }
        self.sync_order_book_demand(cx);
    }

    pub(super) fn cycle_order_book_imbalance_ratio(&mut self, cx: &mut Context<Self>) {
        self.update_order_book_highlights(OrderBookHighlights::with_next_imbalance_ratio, cx);
    }

    pub(super) fn cycle_order_book_large_lots(&mut self, cx: &mut Context<Self>) {
        self.update_order_book_highlights(OrderBookHighlights::with_next_large_lot_quantity, cx);
    }

    fn update_order_book_highlights(
        &mut self,
        change: impl FnOnce(OrderBookHighlights) -> OrderBookHighlights,
        cx: &mut Context<Self>,
    ) {
        self.order_book.update(cx, |order_book, order_book_cx| {
            let highlights = change(order_book.highlights());
            order_book.set_highlights(highlights, order_book_cx);
        });
        self.persistence.mark_dirty();
        cx.notify();
    }

    /// Applies the docked order book's saved columns and highlights.
    pub(super) fn restore_order_book(
        &mut self,
        state: &WorkspaceOrderBookState,
        cx: &mut Context<Self>,
    ) {
        let (chosen_columns, highlights) =
            super::order_book_panel::restored_order_book_state(state);
        self.order_book.update(cx, |order_book, order_book_cx| {
            order_book.set_chosen_columns(chosen_columns, order_book_cx);
            order_book.set_highlights(highlights, order_book_cx);
        });
        self.sync_order_book_demand(cx);
    }

    pub(super) fn workspace_order_book_state(&self, cx: &App) -> Option<WorkspaceOrderBookState> {
        let order_book = self.order_book.read(cx);
        super::order_book_panel::persisted_order_book_state(
            order_book.columns(),
            order_book.highlights(),
        )
    }

    /// Opens, changes or releases the pane's order-book demand when its consumers changed
    /// it. A request the worker could not take is sent again on the next change.
    pub(super) fn sync_order_book_demand(&mut self, cx: &mut Context<Self>) {
        let demand = self.order_book_detail(cx);
        let Some(change) = self.order_flow.order_book_demand_change(demand) else {
            return;
        };
        if change == OrderBookDemandChange::Opening {
            self.order_book
                .update(cx, aeris_terminal_ui::ReadOnlyOrderBookView::clear);
        }
        let key = notification_center::NoticeKey {
            scope: cx.entity_id().as_u64(),
            kind: "order_book_demand",
        };
        if self
            .market_worker
            .try_set_order_book_detail(demand)
            .is_err()
        {
            cx.emit(PaneNoticeEvent::Post(notification_center::UserNotice {
                key,
                severity: notification_center::NoticeSeverity::Error,
                tone: notification_center::NoticeTone::Loss,
                source: notification_center::NoticeSource::Pane(cx.entity_id().as_u64()),
                title: tr!(workspace::ORDER_BOOK_UNAVAILABLE),
                detail: tr!(workspace::ORDER_BOOK_REQUEST_FAILED).into(),
                action: None,
                lifetime: notification_center::NoticeLifetime::UntilCleared,
            }));
        } else {
            self.order_flow.record_order_book_demand(demand);
            cx.emit(PaneNoticeEvent::Clear(key));
        }
    }

    /// Applies a whole docked-panel layout, as when the active pane hands its panels over.
    pub(super) fn apply_side_panels(
        &mut self,
        panels: SidePanelVisibility,
        cx: &mut Context<Self>,
    ) {
        for panel in SidePanel::ALL {
            self.set_side_panel_visible(panel, panels.contains(panel), cx);
        }
    }

    pub(super) fn toggle_context_panel(&mut self, cx: &mut Context<Self>) {
        self.set_context_panel_visible(!self.context_panel.is_visible(), cx);
    }

    pub(super) fn set_context_panel_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        let changed = self.context_panel.set_visible(visible);
        self.context_panel_layout_changed(changed, cx);
    }

    pub(super) fn set_context_panel_height(&mut self, height: f32, cx: &mut Context<Self>) {
        let changed = self.context_panel.set_height(height);
        self.context_panel_layout_changed(changed, cx);
    }

    pub(super) fn set_context_panel_tab(&mut self, tab: ContextPanelTab, cx: &mut Context<Self>) {
        let changed = self.context_panel.set_tab(tab);
        self.context_panel_layout_changed(changed, cx);
    }

    fn context_panel_layout_changed(&mut self, changed: bool, cx: &mut Context<Self>) {
        if changed {
            self.persistence.mark_dirty();
            cx.notify();
        }
    }

    pub(super) fn toggle_context_credential_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.context_panel.toggle_credential_dialog(|| {
            [
                ContextSource::Eia,
                ContextSource::Usda,
                ContextSource::UsdaFas,
                ContextSource::Fred,
            ]
            .into_iter()
            .map(|source| {
                let input = cx.new(|input_cx| {
                    InputState::new(window, input_cx)
                        .placeholder(tr!(workspace::ENTER_NEW_KEY))
                        .masked(true)
                });
                (source, input)
            })
            .collect()
        });
        cx.notify();
    }

    pub(super) fn save_context_api_keys(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.context_panel.take_credential_dialog() else {
            return;
        };
        let entries = dialog
            .inputs
            .into_iter()
            .filter_map(|(source, input)| {
                let value = input.read(cx).value().to_string();
                (!value.trim().is_empty()).then_some((source, value))
            })
            .collect::<Vec<_>>();
        if entries.is_empty() {
            self.context_panel
                .set_credential_message(tr!(workspace::CREDENTIAL_NO_KEYS));
            cx.notify();
            return;
        }
        let Some(service) = self.lifecycle.context_service() else {
            self.context_panel
                .set_credential_message(tr!(workspace::CREDENTIAL_RUNTIME_UNAVAILABLE));
            cx.notify();
            return;
        };
        self.context_panel
            .set_credential_message(tr!(workspace::CREDENTIAL_SAVING));
        let save = cx.background_executor().spawn(async move {
            for (source, value) in entries {
                service.store_api_key(source, value)?;
            }
            Ok::<_, String>(())
        });
        cx.spawn(async move |surface, cx| {
            let result = save.await;
            if let Err(error) = surface.update(cx, |surface, surface_cx| {
                surface.context_panel.set_credential_message(match result {
                    Ok(()) => tr!(workspace::CREDENTIAL_SAVED).to_string(),
                    Err(error) => tr!(workspace::CREDENTIAL_SAVE_FAILED, error = error),
                });
                surface_cx.notify();
            }) && surface.upgrade().is_some()
            {
                diagnostic!("Live pane could not receive context credential save result: {error}");
            }
        })
        .detach();
        cx.notify();
    }

    pub(super) fn take_chart_sync_events(
        &mut self,
    ) -> Vec<aeris_chart_integration::ChartSyncEvent> {
        self.pending_chart_sync_events.drain(..).collect()
    }

    pub(super) fn take_linked_instrument(&mut self) -> Option<InstallProviderInstrument> {
        self.pending_linked_instrument.take()
    }

    pub(super) fn take_linked_interval(&mut self) -> Option<ChartInterval> {
        self.pending_linked_interval.take()
    }

    /// Follows another pane's timeframe. A pane without a market, or whose provider does not
    /// offer the timeframe, keeps its own instead of reporting a failure the user did not cause.
    pub(super) fn apply_linked_interval(
        &mut self,
        interval: ChartInterval,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.product.is_none() || !self.available_intervals().contains(&interval) {
            return false;
        }
        let selected = self.select_interval(interval, cx);
        // A relayed timeframe must never bounce back through the tab's sync.
        self.pending_linked_interval = None;
        selected
    }

    pub(super) fn apply_linked_instrument(
        &mut self,
        instrument: &InstallProviderInstrument,
        cx: &mut Context<Self>,
    ) -> bool {
        // A recording replay belongs to the pane that opened it.
        if aeris_market_runtime::is_recording_replay_provider(&instrument.provider) {
            return false;
        }
        let selected = self.select_installed_instrument(instrument, cx);
        // A relayed selection must never bounce back through the tab's sync.
        self.pending_linked_instrument = None;
        selected
    }

    pub(super) fn apply_linked_chart_event(
        &mut self,
        kind: &aeris_chart_integration::ChartSyncEventKind,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(chart) = self.chart.as_ref() else {
            return false;
        };
        let changed = chart.update(cx, |chart, _| chart.apply_external_sync_event(kind));
        if changed {
            cx.notify();
        }
        changed
    }

    pub(super) fn open_watchlist_symbol_menu_at(
        &mut self,
        trigger_position: gpui::Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_chrome_overlay_at(ChromeOverlay::Instrument, trigger_position, window, cx);
        self.symbol_entry.open_for(SymbolSelectionTarget::Watchlist);
    }

    pub(super) fn toggle_order_book_column_menu(&mut self, cx: &mut Context<Self>) {
        self.chrome.toggle_order_book_column_menu();
        cx.notify();
    }

    pub(super) fn close_order_book_column_menu(&mut self, cx: &mut Context<Self>) {
        if self.chrome.close_order_book_column_menu() {
            cx.notify();
        }
    }

    pub(super) fn close_side_panel(&mut self, panel: SidePanel, cx: &mut Context<Self>) {
        self.set_side_panel_visible(panel, false, cx);
    }

    pub(super) fn set_side_panel_width(&mut self, width: f32, cx: &mut Context<Self>) {
        if self.chrome.set_side_panel_width(width) {
            self.persistence.mark_dirty();
            cx.notify();
        }
    }

    pub(super) fn set_side_panel_split_ratio(&mut self, ratio: f32, cx: &mut Context<Self>) {
        if self.chrome.set_side_panel_split_ratio(ratio) {
            self.persistence.mark_dirty();
            cx.notify();
        }
    }

    /// Copies the chart capture; the task resolves `true` once the image is on the clipboard.
    pub(super) fn copy_chart_capture(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Task<bool>> {
        self.chart
            .as_ref()
            .map(|chart| chart.update(cx, AerisChartView::copy_capture))
    }

    pub(super) fn save_chart_capture(&mut self, cx: &mut Context<Self>) {
        if let Some(chart) = &self.chart {
            chart.update(cx, AerisChartView::save_capture);
        }
    }

    pub(super) fn reset_chart_view(&mut self, cx: &mut Context<Self>) {
        if let Some(chart) = &self.chart {
            chart.update(cx, |chart, chart_cx| {
                chart.reset_view();
                chart_cx.notify();
            });
        }
    }

    pub(super) fn select_drawing_tool(&mut self, tool: DrawingToolChoice, cx: &mut Context<Self>) {
        if let Some(chart) = &self.chart {
            chart.update(cx, |chart, chart_cx| {
                match tool {
                    DrawingToolChoice::Cursor => chart.set_drawing_tool(None),
                    DrawingToolChoice::Kind(kind) => chart.set_drawing_tool(Some(kind)),
                    DrawingToolChoice::Stamp(stamp) => chart.set_drawing_stamp(stamp),
                }
                chart_cx.notify();
            });
            cx.notify();
        }
    }

    pub(super) fn remove_selected_chart_object(&mut self, cx: &mut Context<Self>) {
        if let Some(chart) = &self.chart {
            chart.update(cx, |chart, chart_cx| {
                if chart.remove_selected_chart_object(chart_cx) {
                    chart_cx.notify();
                }
            });
            self.retain_chart_presentation(cx);
            cx.notify();
        }
    }

    pub(super) fn toggle_selected_drawing_lock(&mut self, cx: &mut Context<Self>) {
        if let Some(chart) = &self.chart {
            chart.update(cx, |chart, chart_cx| {
                let locked = chart.selected_drawing_locked();
                if chart.set_selected_drawing_locked(!locked) {
                    chart_cx.notify();
                }
            });
            cx.notify();
        }
    }

    /// Hides or shows every drawing on this pane's chart and on any chart it shows later.
    pub(super) fn set_drawings_visibility(
        &mut self,
        visibility: chart_chrome::ChromeVisibility,
        cx: &mut Context<Self>,
    ) {
        self.chart_chrome.drawings = visibility;
        if let Some(chart) = &self.chart {
            chart.update(cx, |chart, chart_cx| {
                if chart.set_drawings_hidden(!visibility.shown()) {
                    chart_cx.notify();
                }
            });
        }
        cx.notify();
    }

    /// Whether this pane's chart shows its drawings. Arming a tool shows them in Aeris Charts,
    /// so the workspace reads this back after arming to keep its choice in step.
    pub(super) fn chart_drawings_shown(&self, cx: &App) -> bool {
        self.chart
            .as_ref()
            .is_some_and(|chart| !chart.read(cx).drawings_hidden())
    }

    pub(super) fn show_hidden_drawings(&mut self, cx: &mut Context<Self>) {
        if let Some(chart) = &self.chart {
            chart.update(cx, |chart, chart_cx| {
                if chart.show_hidden_drawings() != 0 {
                    chart_cx.notify();
                }
            });
            cx.notify();
        }
    }

    pub(super) fn undo_chart_edit(&mut self, cx: &mut Context<Self>) {
        self.step_chart_history(true, cx);
    }

    pub(super) fn redo_chart_edit(&mut self, cx: &mut Context<Self>) {
        self.step_chart_history(false, cx);
    }

    fn step_chart_history(&mut self, undo: bool, cx: &mut Context<Self>) {
        if let Some(chart) = &self.chart {
            let stepped = chart.update(cx, |chart, chart_cx| {
                if undo {
                    chart.undo(chart_cx)
                } else {
                    chart.redo(chart_cx)
                }
            });
            if stepped {
                cx.notify();
            }
        }
    }

    pub(super) fn clear_drawings(&mut self, cx: &mut Context<Self>) {
        if let Some(chart) = &self.chart {
            chart.update(cx, |chart, chart_cx| {
                chart.clear_drawings();
                chart.cancel_drawing();
                chart_cx.notify();
            });
            cx.notify();
        }
    }

    pub(super) fn open_study_settings_dialog(
        &mut self,
        study_id: StudyInstanceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.studies.is_busy(study_id) {
            Self::post_study_failure(tr!(workspace::STUDY_SETTINGS_BUSY), cx);
            return;
        }
        let Some(active) = self.studies.active_study(study_id).cloned() else {
            Self::post_study_failure(tr!(workspace::STUDY_NO_LONGER_ACTIVE), cx);
            return;
        };
        let Ok(series) = self.current_runtime_series() else {
            Self::post_study_failure(tr!(workspace::CHART_DATA_UNAVAILABLE_FOR_STUDY), cx);
            return;
        };
        let Ok(registration) = self.resolve_runtime_study_registration(&active.persisted, &series)
        else {
            Self::post_study_failure(tr!(workspace::STUDY_SETTINGS_LOAD_FAILED), cx);
            return;
        };
        let mut draft_values = BTreeMap::new();
        let mut inputs = HashMap::new();
        let mut subscriptions = Vec::new();
        for spec in &registration.definition.settings {
            let Some(value) = registration.settings.get(&spec.identifier).cloned() else {
                Self::post_study_failure(tr!(workspace::STUDY_SETTINGS_INCOMPLETE), cx);
                return;
            };
            if let Some(text) = study_setting_input_text(&value) {
                let input = cx.new(|input_cx| InputState::new(window, input_cx));
                input.update(cx, |input, input_cx| {
                    input.set_value(text, window, input_cx);
                });
                subscriptions.push(preview_on_change(
                    &input,
                    window,
                    cx,
                    Self::preview_study_settings_dialog,
                ));
                inputs.insert(spec.identifier.clone(), input);
            }
            draft_values.insert(spec.identifier.clone(), value);
        }
        let saved_colors = persisted_study_output_colors(&active.persisted);
        let output_colors = self.chart.as_ref().map_or_else(Vec::new, |chart| {
            let chart = chart.read(cx);
            registration
                .definition
                .outputs
                .iter()
                .enumerate()
                .filter(|(_, output)| matches!(output.plot, StudyPlotKind::Line))
                .filter_map(|(output_index, output)| {
                    Some(StudyOutputColorDraft {
                        output_index,
                        label: output.title.clone(),
                        color: saved_colors.get(output_index).cloned().flatten(),
                        default_color: chart
                            .study_output_default_color(study_id.get(), output_index)?,
                    })
                })
                .collect()
        });
        self.open_indicator_settings_dialog(
            IndicatorSettingsDialog::Study(StudySettingsDialogState {
                study_id,
                title: study_display_name(&active.persisted.identifier),
                original: active.persisted.clone(),
                specs: registration.definition.settings,
                draft_values,
                line_width: persisted_study_line_width(&active.persisted),
                output_colors,
                color_picker: None,
                inputs,
                _subscriptions: subscriptions,
                menu: None,
                message: None,
            }),
            cx,
        );
    }

    /// Cancels whichever settings dialog is open, restoring everything it previewed.
    pub(super) fn cancel_indicator_settings_dialog(&mut self, cx: &mut Context<Self>) {
        match &self.indicator_settings_dialog {
            Some(IndicatorSettingsDialog::Study(_)) => self.close_study_settings_dialog(cx),
            Some(IndicatorSettingsDialog::BigTrades(_)) => self.close_big_trades_dialog(cx),
            Some(IndicatorSettingsDialog::Volume(_)) => self.close_volume_dialog(cx),
            Some(IndicatorSettingsDialog::OrderFlow(_)) => self.close_order_flow_dialog(cx),
            Some(IndicatorSettingsDialog::SessionProfile(_)) => {
                self.close_session_profile_dialog(cx);
            }
            Some(IndicatorSettingsDialog::Drawing(_)) => {
                self.close_drawing_settings_dialog(false, cx);
            }
            None => {}
        }
    }

    /// Replaces any open indicator settings dialog and dismisses the chrome menus.
    pub(super) fn open_indicator_settings_dialog(
        &mut self,
        dialog: IndicatorSettingsDialog,
        cx: &mut Context<Self>,
    ) {
        self.close_drawing_settings_dialog(false, cx);
        let kind = match &dialog {
            IndicatorSettingsDialog::Study(_) => "study",
            IndicatorSettingsDialog::Volume(_) => "volume_settings",
            IndicatorSettingsDialog::BigTrades(_) => "big_trades_settings",
            IndicatorSettingsDialog::OrderFlow(_) => "order_flow_settings",
            IndicatorSettingsDialog::SessionProfile(_) => "session_profile_settings",
            IndicatorSettingsDialog::Drawing(_) => "drawing",
        };
        self.indicator_settings_dialog = Some(dialog);
        Self::clear_indicator_failure(kind, cx);
        self.chrome.dismiss();
        self.chrome.set_selection(0);
        cx.notify();
    }

    pub(super) const fn study_settings_dialog(&self) -> Option<&StudySettingsDialogState> {
        match &self.indicator_settings_dialog {
            Some(IndicatorSettingsDialog::Study(dialog)) => Some(dialog),
            _ => None,
        }
    }

    const fn study_settings_dialog_mut(&mut self) -> Option<&mut StudySettingsDialogState> {
        match &mut self.indicator_settings_dialog {
            Some(IndicatorSettingsDialog::Study(dialog)) => Some(dialog),
            _ => None,
        }
    }

    pub(super) const fn big_trades_dialog(&self) -> Option<&BigTradesDialogState> {
        match &self.indicator_settings_dialog {
            Some(IndicatorSettingsDialog::BigTrades(dialog)) => Some(dialog),
            _ => None,
        }
    }

    const fn big_trades_dialog_mut(&mut self) -> Option<&mut BigTradesDialogState> {
        match &mut self.indicator_settings_dialog {
            Some(IndicatorSettingsDialog::BigTrades(dialog)) => Some(dialog),
            _ => None,
        }
    }

    pub(super) const fn volume_dialog(&self) -> Option<&VolumeDialogState> {
        match &self.indicator_settings_dialog {
            Some(IndicatorSettingsDialog::Volume(dialog)) => Some(dialog),
            _ => None,
        }
    }

    const fn volume_dialog_mut(&mut self) -> Option<&mut VolumeDialogState> {
        match &mut self.indicator_settings_dialog {
            Some(IndicatorSettingsDialog::Volume(dialog)) => Some(dialog),
            _ => None,
        }
    }

    /// The open-dropdown slot of the indicator dialog; the drawing dialog keeps its own menus.
    const fn indicator_settings_menu_mut(&mut self) -> Option<&mut Option<String>> {
        match &mut self.indicator_settings_dialog {
            Some(IndicatorSettingsDialog::Study(dialog)) => Some(&mut dialog.menu),
            Some(IndicatorSettingsDialog::BigTrades(dialog)) => Some(&mut dialog.menu),
            Some(IndicatorSettingsDialog::Volume(dialog)) => Some(&mut dialog.menu),
            Some(IndicatorSettingsDialog::OrderFlow(dialog)) => Some(&mut dialog.menu),
            Some(IndicatorSettingsDialog::SessionProfile(dialog)) => Some(&mut dialog.menu),
            Some(IndicatorSettingsDialog::Drawing(_)) | None => None,
        }
    }

    /// Opens a setting's dropdown, closing any other dropdown or color picker, or closes it
    /// when it is already open.
    pub(super) fn toggle_indicator_settings_menu(&mut self, menu: &str, cx: &mut Context<Self>) {
        if let Some(dialog) = self.volume_dialog_mut() {
            dialog.color_picker = None;
        }
        if let Some(dialog) = self.study_settings_dialog_mut() {
            dialog.color_picker = None;
        }
        if let Some(dialog) = self.order_flow_dialog_mut() {
            dialog.color_picker = None;
        }
        if let Some(open) = self.indicator_settings_menu_mut() {
            *open = (open.as_deref() != Some(menu)).then(|| menu.to_string());
            cx.notify();
        }
    }

    pub(super) fn close_indicator_settings_menu(&mut self, cx: &mut Context<Self>) {
        if self
            .indicator_settings_menu_mut()
            .is_some_and(|open| open.take().is_some())
        {
            cx.notify();
        }
    }

    pub(super) fn set_study_settings_line_width(&mut self, width: u8, cx: &mut Context<Self>) {
        if let Some(dialog) = self.study_settings_dialog_mut()
            && dialog.line_width != width
        {
            dialog.line_width = width;
            self.preview_study_settings_dialog(cx);
        }
    }

    pub(super) fn toggle_study_dialog_color_picker(
        &mut self,
        target: StudyColorPickerTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(dialog) = self.study_settings_dialog_mut() else {
            return;
        };
        dialog.menu = None;
        if dialog
            .color_picker
            .as_ref()
            .is_some_and(|picker| picker.target == target)
        {
            dialog.color_picker = None;
        } else {
            let current = match &target {
                StudyColorPickerTarget::Output(output_index) => dialog
                    .output_colors
                    .iter()
                    .find(|draft| draft.output_index == *output_index)
                    .map(|draft| draft.effective_color().to_ascii_uppercase()),
                StudyColorPickerTarget::Setting(identifier) => {
                    match dialog.draft_values.get(identifier) {
                        Some(StudySettingValue::Color(color)) => {
                            Some(color.to_hex().to_ascii_uppercase())
                        }
                        _ => None,
                    }
                }
            };
            if let Some(current) = current {
                let input = cx.new(|input_cx| InputState::new(window, input_cx));
                input.update(cx, |input, input_cx| {
                    input.set_value(current, window, input_cx);
                });
                dialog.color_picker = Some(DialogColorPickerState {
                    target,
                    input,
                    error: None,
                });
            }
        }
        cx.notify();
    }

    pub(super) fn close_study_dialog_color_picker(&mut self, cx: &mut Context<Self>) {
        if let Some(dialog) = self.study_settings_dialog_mut()
            && dialog.color_picker.take().is_some()
        {
            cx.notify();
        }
    }

    pub(super) fn set_study_dialog_color(
        &mut self,
        target: StudyColorPickerTarget,
        color: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(dialog) = self.study_settings_dialog_mut() else {
            return;
        };
        let normalized = normalize_hex_color(color);
        if let Some(picker) = &mut dialog.color_picker
            && picker.target == target
        {
            picker.error = normalized
                .is_none()
                .then(|| tr!(workspace::HEX_COLOR_HINT).to_string());
        }
        if let Some(color) = normalized {
            match target {
                StudyColorPickerTarget::Output(output_index) => {
                    if let Some(draft) = dialog
                        .output_colors
                        .iter_mut()
                        .find(|draft| draft.output_index == output_index)
                    {
                        draft.color =
                            (!color.eq_ignore_ascii_case(&draft.default_color)).then_some(color);
                        return self.preview_study_settings_dialog(cx);
                    }
                }
                StudyColorPickerTarget::Setting(identifier) => {
                    if let Some(parsed) = aeris_market_runtime::study::StudyColor::parse_hex(&color)
                    {
                        dialog
                            .draft_values
                            .insert(identifier, StudySettingValue::Color(parsed));
                        return self.preview_study_settings_dialog(cx);
                    }
                }
            }
        }
        cx.notify();
    }

    /// Sets a study's durable stroke width and line colors and shows them on the chart.
    fn apply_study_style(
        &mut self,
        study_id: StudyInstanceId,
        line_width: u32,
        output_colors: &[String],
        cx: &mut Context<Self>,
    ) {
        let Some((changed, persisted)) =
            self.studies.set_style(study_id, line_width, output_colors)
        else {
            return;
        };
        let width = persisted_study_line_width(persisted);
        if changed {
            self.persistence.mark_dirty();
        }
        let colors = output_colors
            .iter()
            .map(|color| (!color.is_empty()).then(|| color.clone()))
            .collect::<Vec<_>>();
        if let Some(chart) = &self.chart {
            chart.update(cx, |chart, chart_cx| {
                let width_changed = chart.set_study_line_width(study_id.get(), width);
                if chart.set_study_output_colors(study_id.get(), &colors) || width_changed {
                    chart_cx.notify();
                }
            });
        }
    }

    pub(super) fn open_study_editor_dialog(
        &mut self,
        data_root: &std::path::Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.study_editor.is_none() {
            let theme = self.theme;
            self.study_editor = Some(StudyEditorDialogState::open(data_root, &theme, window, cx));
        }
        cx.notify();
    }

    pub(super) fn open_study_editor_for_project(
        &mut self,
        identifier: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Ok(root) = aeris_platform_runtime::active_data_root() else {
            return;
        };
        let theme = self.theme;
        if let Some(dialog) = self.study_editor.as_mut() {
            dialog.select_project(identifier.to_string(), window, cx);
        } else {
            self.study_editor = Some(StudyEditorDialogState::open_for_project(
                root.path(),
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
        data_root: &std::path::Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.study_editor.is_some() {
            self.study_editor = None;
        } else {
            let theme = self.theme;
            self.study_editor = Some(StudyEditorDialogState::open(data_root, &theme, window, cx));
        }
        cx.notify();
    }

    pub(super) fn close_study_editor_dialog(&mut self, cx: &mut Context<Self>) {
        if self.study_editor.take().is_some() {
            cx.notify();
        }
    }

    pub(super) fn toggle_study_editor_dock(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = self.study_editor.as_mut() {
            editor.dock = match editor.dock {
                StudyEditorDock::Right => StudyEditorDock::Bottom,
                StudyEditorDock::Bottom => StudyEditorDock::Right,
            };
            editor.popover = StudyEditorPopover::None;
            cx.notify();
        }
    }

    pub(super) fn toggle_study_editor_expanded(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = self.study_editor.as_mut() {
            match editor.dock {
                StudyEditorDock::Right => {
                    editor.maximized = !editor.maximized;
                }
                StudyEditorDock::Bottom => {
                    editor.height = if editor.height >= 480.0 { 340.0 } else { 540.0 };
                }
            }
            cx.notify();
        }
    }

    pub(super) fn toggle_study_editor_minimap(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = self.study_editor.as_mut() {
            editor.minimap = !editor.minimap;
            cx.notify();
        }
    }

    pub(super) fn set_study_editor_width(&mut self, width: f32, cx: &mut Context<Self>) {
        if let Some(editor) = self.study_editor.as_mut() {
            editor.maximized = false;
            let clamped = width.clamp(380.0, 1400.0);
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

    pub(super) fn set_indicator_menu_section(
        &mut self,
        section: super::pane_chrome_state::IndicatorMenuSection,
        cx: &mut Context<Self>,
    ) {
        if self.chrome.set_indicator_section(section) {
            cx.notify();
        }
    }

    pub(super) fn toggle_study_editor_find(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = self.study_editor.as_mut() {
            editor.find_open = !editor.find_open;
            editor.popover = StudyEditorPopover::None;
            cx.notify();
        }
    }

    pub(super) fn close_study_editor_find(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = self.study_editor.as_mut() {
            editor.find_open = false;
            cx.notify();
        }
    }

    pub(super) fn toggle_study_editor_snippets(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = self.study_editor.as_mut() {
            editor.snippets_open = !editor.snippets_open;
            editor.popover = StudyEditorPopover::None;
            cx.notify();
        }
    }

    pub(super) fn close_study_editor_snippets(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = self.study_editor.as_mut() {
            editor.snippets_open = false;
            cx.notify();
        }
    }

    pub(super) fn toggle_study_editor_console(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = self.study_editor.as_mut() {
            if editor.console_open
                && editor.bottom_tab == super::study_editor_dialog::StudyEditorBottomTab::Console
            {
                editor.console_open = false;
            } else {
                editor.bottom_tab = super::study_editor_dialog::StudyEditorBottomTab::Console;
                editor.console_open = true;
            }
            editor.popover = StudyEditorPopover::None;
            cx.notify();
        }
    }

    pub(super) fn toggle_study_editor_strategy_tester(&mut self, cx: &mut Context<Self>) {
        self.sync_strategy_tester_charts(false, cx);
        if let Some(editor) = self.study_editor.as_mut() {
            if editor.console_open
                && editor.bottom_tab
                    == super::study_editor_dialog::StudyEditorBottomTab::StrategyTester
            {
                editor.console_open = false;
            } else {
                editor.bottom_tab =
                    super::study_editor_dialog::StudyEditorBottomTab::StrategyTester;
                editor.console_open = true;
            }
            editor.popover = StudyEditorPopover::None;
            cx.notify();
        }
    }

    pub(super) fn set_strategy_tester_subtab(
        &mut self,
        subtab: super::strategy_tester_panel::StrategyTesterSubtab,
        cx: &mut Context<Self>,
    ) {
        if let Some(editor) = self.study_editor.as_mut() {
            editor.strategy_subtab = subtab;
            cx.notify();
        }
    }

    pub(super) fn study_editor_symbol_timeframe(&self) -> String {
        let symbol = self
            .product
            .as_ref()
            .map(|p| p.display_symbol.as_str())
            .unwrap_or("");
        let tf = self.interval.label();
        if symbol.is_empty() {
            tf.to_string()
        } else {
            format!("{symbol} · {tf}")
        }
    }

    pub(super) fn sync_strategy_tester_charts(
        &mut self,
        auto_open: bool,
        cx: &mut Context<Self>,
    ) {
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
            let key = super::strategy_tester_panel::StrategyReportKey::of(&report);
            let changed = editor.strategy_report_key != Some(key);
            if changed {
                editor.strategy_report_key = Some(key);
            }
            if auto_open && editor.diagnostics.is_empty() {
                editor.bottom_tab =
                    super::study_editor_dialog::StudyEditorBottomTab::StrategyTester;
                editor.console_open = true;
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
                chart.set_data(&eq_spec, theme);
                chart_cx.notify();
            });
            dd_chart.update(cx, |chart, chart_cx| {
                chart.set_data(&dd_spec, theme);
                chart_cx.notify();
            });
        }
    }

    pub(super) fn close_study_editor_console(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = self.study_editor.as_mut() {
            editor.console_open = false;
            cx.notify();
        }
    }

    pub(super) fn clear_study_editor_console(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = self.study_editor.as_mut() {
            editor.diagnostics.clear();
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
            #[allow(clippy::cast_precision_loss)]
            let elapsed_ms = (telemetry.elapsed_micros as f64) / 1000.0;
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
            editor.line_numbers = !editor.line_numbers;
            cx.notify();
        }
    }

    pub(super) fn toggle_study_editor_word_wrap(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(editor) = self.study_editor.as_mut() {
            editor.word_wrap = !editor.word_wrap;
            let wrap = editor.word_wrap;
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

    #[allow(clippy::too_many_lines)]
    pub(super) fn attach_compiled_wasm_study_to_chart(
        &mut self,
        identifier: &str,
        revision: u32,
        spec: &super::study_editor_store::ParsedStudySpec,
        compiled: aeris_study_sdk::wasm_runtime::CompiledWasmStudy,
        telemetry_sink: Option<aeris_study_sdk::wasm_runtime::WasmStudyTelemetrySink>,
        cx: &mut Context<Self>,
    ) {
        let status = match self.current_runtime_series() {
            Err(error) => format!("Chart not ready: {error}"),
            Ok(series) => {
                let registration =
                    super::study_editor_store::build_wasm_study_registration_with_telemetry(
                        identifier,
                        &series,
                        spec,
                        std::collections::BTreeMap::new(),
                        compiled,
                        telemetry_sink,
                    );
                let persisted_settings: Vec<WorkspaceStudySettingState> = spec
                    .inputs
                    .iter()
                    .map(|input| WorkspaceStudySettingState {
                        identifier: input.identifier.clone(),
                        value: Some(persisted_study_setting_value(&input.default)),
                    })
                    .collect();
                let output_identifiers: Vec<String> = spec
                    .outputs
                    .iter()
                    .map(|out| out.identifier.clone())
                    .collect();
                let output_colors: Vec<String> = if spec.outputs.iter().any(|o| o.color.is_some()) {
                    spec.outputs
                        .iter()
                        .map(|o| o.color.clone().unwrap_or_default())
                        .collect()
                } else {
                    Vec::new()
                };
                let existing = self
                    .studies
                    .active()
                    .iter()
                    .find(|active| active.persisted.identifier == identifier)
                    .map(|active| {
                        (
                            active.study_id,
                            active.persisted.output_identifiers.clone(),
                            active
                                .persisted
                                .settings
                                .iter()
                                .map(|s| s.identifier.clone())
                                .collect::<Vec<_>>(),
                        )
                    });
                let new_setting_identifiers: Vec<String> = spec
                    .inputs
                    .iter()
                    .map(|input| input.identifier.clone())
                    .collect();
                if let Some((study_id, ref existing_outputs, ref existing_settings)) = existing
                    && *existing_outputs == output_identifiers
                    && *existing_settings == new_setting_identifiers
                {
                    if let Some(chart) = &self.chart {
                        let fmt = spec.value_format;
                        chart.update(cx, |chart, _| {
                            chart.set_study_value_format(study_id.get(), fmt);
                        });
                    }
                    self.apply_study_style(study_id, spec.line_width, &output_colors, cx);
                    match self
                        .market_worker
                        .try_reinitialize_study(study_id, registration)
                    {
                        Ok(()) => format!("Reloaded sandboxed WASM study `{identifier}` on chart"),
                        Err(TrySendError::Full(_)) => {
                            "Study request queue is busy; try again".to_string()
                        }
                        Err(TrySendError::Disconnected(_)) => {
                            "Study runtime is unavailable".to_string()
                        }
                    }
                } else {
                    if let Some((old_study_id, _, _)) = existing {
                        let _ = self.market_worker.try_remove_study(old_study_id).ok();
                    }
                    match self.studies.allocate_local_id() {
                        None => "Study identity limit reached".to_string(),
                        Some(local_id) => {
                            let persisted = WorkspaceChartStudyState {
                                line_width: spec.line_width,
                                output_colors,
                                local_id,
                                identifier: identifier.to_owned(),
                                implementation_revision: revision,
                                settings: persisted_settings,
                                dependencies: vec![WorkspaceStudyDependencyState {
                                    kind: WorkspaceStudyDependencyKind::CurrentChartSeries as i32,
                                    streams: if spec.requires_order_flow
                                        || spec.requires_liquidations
                                    {
                                        vec![
                                            WorkspaceStudyMarketStream::Bars as i32,
                                            WorkspaceStudyMarketStream::Trades as i32,
                                        ]
                                    } else {
                                        vec![WorkspaceStudyMarketStream::Bars as i32]
                                    },
                                    ..WorkspaceStudyDependencyState::default()
                                }],
                                visible: true,
                                output_identifiers,
                            };
                            match self.market_worker.try_register_study(registration) {
                                Ok(sequence) => {
                                    self.studies.insert_pending(
                                        sequence,
                                        PendingRuntimeStudyState {
                                            persisted,
                                            resolved_chart_series: Some(series),
                                            remove_on_registration: false,
                                            persist_on_registration: true,
                                            blocked: false,
                                        },
                                    );
                                    self.persistence.mark_dirty();
                                    format!("Added sandboxed WASM study `{identifier}` to chart")
                                }
                                Err(TrySendError::Full(_)) => {
                                    "Study request queue is busy; try again".to_string()
                                }
                                Err(TrySendError::Disconnected(_)) => {
                                    "Study runtime is unavailable".to_string()
                                }
                            }
                        }
                    }
                }
            }
        };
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

    pub(super) fn close_study_settings_dialog(&mut self, cx: &mut Context<Self>) {
        let Some((study_id, original)) = self
            .study_settings_dialog()
            .map(|dialog| (dialog.study_id, dialog.original.clone()))
        else {
            return;
        };
        self.indicator_settings_dialog = None;
        // A study removed while the dialog was open has nothing left to restore.
        if self.studies.is_active(study_id) {
            self.apply_study_style(study_id, original.line_width, &original.output_colors, cx);
            if self
                .request_study_settings(study_id, original.settings, cx)
                .is_err()
            {
                Self::post_study_failure(tr!(workspace::STUDY_SETTINGS_RESTORE_FAILED), cx);
            }
        }
        cx.notify();
    }

    pub(super) fn remove_runtime_study(
        &mut self,
        study_id: StudyInstanceId,
        cx: &mut Context<Self>,
    ) {
        if self.studies.is_removing(study_id) {
            return;
        }
        if !self.studies.is_active(study_id) {
            Self::post_indicator_failure(
                "study",
                tr!(workspace::STUDY_UNAVAILABLE),
                tr!(workspace::STUDY_NO_LONGER_ACTIVE),
                cx,
            );
            return;
        }
        let removed = self.shown_study_states(Some(study_id), cx);
        if self.request_study_removal(study_id, cx) {
            Self::clear_indicator_failure("study", cx);
            self.record_runtime_study_edit(false, removed, cx);
        }
        cx.notify();
    }

    /// Queues the removal of an active study and closes its settings; a refusal is reported.
    fn request_study_removal(&mut self, study_id: StudyInstanceId, cx: &mut Context<Self>) -> bool {
        if self.market_worker.try_remove_study(study_id).is_err() {
            Self::post_indicator_failure(
                "study",
                tr!(workspace::STUDY_UNAVAILABLE),
                tr!(workspace::STUDY_REMOVE_FAILED),
                cx,
            );
            return false;
        }
        self.studies.mark_removing(study_id);
        if self
            .study_settings_dialog()
            .is_some_and(|dialog| dialog.study_id == study_id)
        {
            self.indicator_settings_dialog = None;
        }
        true
    }

    pub(super) fn set_study_setting_boolean(
        &mut self,
        identifier: &str,
        value: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(dialog) = self.study_settings_dialog_mut() {
            dialog
                .draft_values
                .insert(identifier.to_string(), StudySettingValue::Boolean(value));
            self.preview_study_settings_dialog(cx);
        }
    }

    pub(super) fn select_study_setting_choice(
        &mut self,
        identifier: &str,
        value: &str,
        cx: &mut Context<Self>,
    ) {
        if let Some(dialog) = self.study_settings_dialog_mut() {
            dialog.draft_values.insert(
                identifier.to_string(),
                StudySettingValue::Choice(value.to_string()),
            );
            self.preview_study_settings_dialog(cx);
        }
    }

    pub(super) fn select_study_setting_timeframe(
        &mut self,
        identifier: &str,
        label: &str,
        cx: &mut Context<Self>,
    ) {
        if let Some(timeframe) = aeris_market_runtime::study::StudyTimeframe::parse_label(label)
            && let Some(dialog) = self.study_settings_dialog_mut()
        {
            dialog.draft_values.insert(
                identifier.to_string(),
                StudySettingValue::Timeframe(timeframe),
            );
            self.preview_study_settings_dialog(cx);
        }
    }

    pub(super) fn select_study_setting_source(
        &mut self,
        identifier: &str,
        label: &str,
        cx: &mut Context<Self>,
    ) {
        if let Some(source) = aeris_market_runtime::study::StudySource::parse_label(label)
            && let Some(dialog) = self.study_settings_dialog_mut()
        {
            dialog
                .draft_values
                .insert(identifier.to_string(), StudySettingValue::Source(source));
            self.preview_study_settings_dialog(cx);
        }
    }

    pub(super) fn select_study_setting_session(
        &mut self,
        identifier: &str,
        label: &str,
        cx: &mut Context<Self>,
    ) {
        if let Some(session) = aeris_market_runtime::study::StudySession::parse_label(label)
            && let Some(dialog) = self.study_settings_dialog_mut()
        {
            dialog
                .draft_values
                .insert(identifier.to_string(), StudySettingValue::Session(session));
            self.preview_study_settings_dialog(cx);
        }
    }

    pub(super) fn reset_study_settings_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(IndicatorSettingsDialog::Study(dialog)) = &mut self.indicator_settings_dialog
        else {
            return;
        };
        let default_line_width = self
            .studies
            .active_study(dialog.study_id)
            .map_or(DEFAULT_STUDY_LINE_WIDTH, |state| {
                default_study_line_width(&state.persisted.identifier)
            });
        for spec in &dialog.specs {
            let value = spec.default.clone();
            if let Some(text) = study_setting_input_text(&value)
                && let Some(input) = dialog.inputs.get(&spec.identifier)
            {
                input.update(cx, |input, input_cx| {
                    input.set_value(text, window, input_cx);
                });
            }
            dialog.draft_values.insert(spec.identifier.clone(), value);
        }
        dialog.line_width = default_line_width;
        for draft in &mut dialog.output_colors {
            draft.color = None;
        }
        dialog.color_picker = None;
        self.preview_study_settings_dialog(cx);
    }

    /// Apply: keeps what the chart already shows, closing only when every setting is valid. A
    /// reinitialization still in flight completes after the dialog closes.
    pub(super) fn save_study_settings_dialog(&mut self, cx: &mut Context<Self>) {
        match self.apply_study_settings_draft(cx) {
            Ok(()) => {
                self.indicator_settings_dialog = None;
                cx.notify();
            }
            Err(message) => self.show_study_settings_message(Some(message), cx),
        }
    }

    /// Shows the dialog's style and settings on the chart, or why they cannot be shown.
    fn preview_study_settings_dialog(&mut self, cx: &mut Context<Self>) {
        let result = self.apply_study_settings_draft(cx);
        self.show_study_settings_message(result.err(), cx);
    }

    /// Applies the dialog's style at once and requests its settings from the runtime. The style
    /// applies even while a typed setting is invalid.
    fn apply_study_settings_draft(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        let Some(dialog) = self.study_settings_dialog() else {
            return Ok(());
        };
        let study_id = dialog.study_id;
        let Some(output_count) = self
            .studies
            .active_study(study_id)
            .map(|state| state.persisted.output_identifiers.len())
        else {
            return Err(tr!(workspace::STUDY_INACTIVE).to_string());
        };
        let line_width = dialog.line_width;
        let output_colors = persisted_output_colors(output_count, &dialog.output_colors);
        let settings = dialog
            .specs
            .iter()
            .map(|spec| {
                study_setting_value_from_dialog(dialog, spec, cx).map(|value| {
                    WorkspaceStudySettingState {
                        identifier: spec.identifier.clone(),
                        value: Some(persisted_study_setting_value(&value)),
                    }
                })
            })
            .collect::<Result<Vec<_>, _>>();
        self.apply_study_style(study_id, u32::from(line_width), &output_colors, cx);
        self.request_study_settings(study_id, settings?, cx)
    }

    /// Reinitializes a study with `settings` unless it already computes them. While an earlier
    /// reinitialization is in flight the newest settings wait in `queued_settings` and are sent
    /// once the runtime answers, so editing keeps at most one request per study in flight.
    fn request_study_settings(
        &mut self,
        study_id: StudyInstanceId,
        settings: Vec<WorkspaceStudySettingState>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let replacement = match self.studies.request_settings(study_id, settings) {
            StudySettingsRequest::Inactive => {
                return Err(tr!(workspace::STUDY_INACTIVE).to_string());
            }
            StudySettingsRequest::Waiting | StudySettingsRequest::Unchanged => return Ok(()),
            StudySettingsRequest::Reinitialize(replacement) => replacement,
        };
        let (series, registration) = self.current_runtime_series().and_then(|series| {
            self.resolve_runtime_study_registration(&replacement, &series)
                .map(|registration| (series, registration))
        })?;
        if !self.retry_automatic_study_removals(cx) {
            return Err(tr!(workspace::STUDY_CANCEL_WAITING).to_string());
        }
        match self
            .market_worker
            .try_reinitialize_study(study_id, registration)
        {
            Ok(()) => {
                self.studies.begin_reinitialization(
                    study_id,
                    PendingStudyReinitialization {
                        series,
                        replacement_settings: Some(replacement.settings),
                    },
                );
                Ok(())
            }
            Err(TrySendError::Full(_)) => {
                Err(tr!(workspace::STUDY_SETTINGS_QUEUE_BUSY).to_string())
            }
            Err(TrySendError::Disconnected(_)) => {
                Err(tr!(workspace::STUDY_RUNTIME_UNAVAILABLE).to_string())
            }
        }
    }

    /// Sends the settings that waited for a study's previous reinitialization to finish.
    fn send_queued_study_settings(&mut self, study_id: StudyInstanceId, cx: &mut Context<Self>) {
        let Some(settings) = self.studies.take_queued_settings(study_id) else {
            return;
        };
        let Err(message) = self.request_study_settings(study_id, settings, cx) else {
            return;
        };
        if let Some(dialog) = self.study_settings_dialog_mut()
            && dialog.study_id == study_id
        {
            dialog.message = Some(message);
            cx.notify();
        } else {
            Self::post_study_failure(tr!(workspace::STUDY_SETTINGS_APPLY_FAILED), cx);
        }
    }

    fn show_study_settings_message(&mut self, message: Option<String>, cx: &mut Context<Self>) {
        if let Some(dialog) = self.study_settings_dialog_mut() {
            dialog.message = message;
        }
        cx.notify();
    }

    /// Opens the chart's big-trades settings; every valid edit previews on the chart. An
    /// automatic filter seeds the fixed minimum with the volume it currently applies, so
    /// switching to a fixed filter starts there.
    pub(super) fn open_big_trades_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((settings, threshold)) = self.chart.as_ref().map(|chart| {
            let chart = chart.read(cx);
            (
                chart.order_flow_settings().big_trades,
                chart.big_trades_threshold(),
            )
        }) else {
            return;
        };
        let Some(settings) = settings else {
            Self::post_indicator_failure(
                "big_trades_settings",
                tr!(workspace::ORDER_FLOW_UNAVAILABLE),
                tr!(workspace::BIG_TRADES_REMOVED),
                cx,
            );
            return;
        };
        let (intensity, fixed_minimum) = big_trades_filter_draft(settings.filter);
        let minimum_volume = cx.new(|input_cx| {
            InputState::new(window, input_cx).placeholder(tr!(workspace::ORDER_VOLUME))
        });
        if let Some(volume) = fixed_minimum.or(threshold) {
            minimum_volume.update(cx, |input, input_cx| {
                input.set_value(big_trades_volume_text(volume), window, input_cx);
            });
        }
        let subscriptions = vec![preview_on_change(
            &minimum_volume,
            window,
            cx,
            Self::preview_big_trades_dialog,
        )];
        self.open_indicator_settings_dialog(
            IndicatorSettingsDialog::BigTrades(BigTradesDialogState {
                original: settings,
                intensity,
                size: settings.size,
                show_volume: settings.show_volume,
                minimum_volume,
                menu: None,
                message: None,
                _subscriptions: subscriptions,
            }),
            cx,
        );
    }

    /// Cancel: closes the dialog and restores the settings it opened with.
    pub(super) fn close_big_trades_dialog(&mut self, cx: &mut Context<Self>) {
        let Some(original) = self.big_trades_dialog().map(|dialog| dialog.original) else {
            return;
        };
        self.indicator_settings_dialog = None;
        // Big trades removed while the dialog was open has nothing left to restore.
        if let Err(error) =
            self.apply_big_trades_settings(original.filter, original.size, original.show_volume, cx)
        {
            aeris_observability::diagnostic!("Big trades dialog restore skipped: {error}");
        }
        cx.notify();
    }

    /// Shows the dialog's settings on the chart, or why they cannot be shown.
    fn preview_big_trades_dialog(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = self.big_trades_dialog() else {
            return;
        };
        let (size, show_volume) = (dialog.size, dialog.show_volume);
        let result = big_trades_dialog_filter(dialog, cx)
            .and_then(|filter| self.apply_big_trades_settings(filter, size, show_volume, cx));
        if let Some(dialog) = self.big_trades_dialog_mut() {
            dialog.message = result.err();
        }
        cx.notify();
    }

    /// Hands the big-trades settings to the order-flow settings owner. Visibility stays with the
    /// legend.
    fn apply_big_trades_settings(
        &mut self,
        filter: BigTradesFilter,
        size: BigTradesSize,
        show_volume: bool,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let Some(mut settings) = self.chart_order_flow_settings(cx) else {
            return Err(tr!(workspace::CHART_UNAVAILABLE_DIALOG).to_string());
        };
        let Some(current) = settings.big_trades else {
            return Err(tr!(workspace::BIG_TRADES_REMOVED_DIALOG).to_string());
        };
        let replacement = BigTradesSettings {
            filter,
            size,
            show_volume,
            visible: current.visible,
        };
        if replacement == current {
            return Ok(());
        }
        settings.big_trades = Some(replacement);
        if self.set_chart_order_flow_settings(settings, cx) {
            Ok(())
        } else {
            Err(tr!(workspace::CHART_APPLY_SETTINGS_FAILED).to_string())
        }
    }

    pub(super) fn set_big_trades_dialog_filter(
        &mut self,
        intensity: Option<BigTradesIntensity>,
        cx: &mut Context<Self>,
    ) {
        if let Some(dialog) = self.big_trades_dialog_mut()
            && dialog.intensity != intensity
        {
            dialog.intensity = intensity;
            self.preview_big_trades_dialog(cx);
        }
    }

    pub(super) fn set_big_trades_dialog_size(
        &mut self,
        size: BigTradesSize,
        cx: &mut Context<Self>,
    ) {
        if let Some(dialog) = self.big_trades_dialog_mut()
            && dialog.size != size
        {
            dialog.size = size;
            self.preview_big_trades_dialog(cx);
        }
    }

    pub(super) fn set_big_trades_dialog_show_volume(
        &mut self,
        show_volume: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(dialog) = self.big_trades_dialog_mut()
            && dialog.show_volume != show_volume
        {
            dialog.show_volume = show_volume;
            self.preview_big_trades_dialog(cx);
        }
    }

    pub(super) fn reset_big_trades_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.big_trades_dialog_mut() else {
            return;
        };
        let defaults = BigTradesSettings::default();
        let (intensity, fixed_minimum) = big_trades_filter_draft(defaults.filter);
        if let Some(volume) = fixed_minimum {
            dialog.minimum_volume.update(cx, |input, input_cx| {
                input.set_value(big_trades_volume_text(volume), window, input_cx);
            });
        }
        dialog.intensity = intensity;
        dialog.size = defaults.size;
        dialog.show_volume = defaults.show_volume;
        self.preview_big_trades_dialog(cx);
    }

    /// Apply: keeps the settings the chart already shows, closing only when they are valid.
    pub(super) fn apply_big_trades_dialog(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = self.big_trades_dialog() else {
            return;
        };
        let (size, show_volume) = (dialog.size, dialog.show_volume);
        let applied = big_trades_dialog_filter(dialog, cx)
            .and_then(|filter| self.apply_big_trades_settings(filter, size, show_volume, cx));
        match applied {
            Ok(()) => {
                self.indicator_settings_dialog = None;
                cx.notify();
            }
            Err(message) => self.show_big_trades_message(message, cx),
        }
    }

    fn show_big_trades_message(&mut self, message: String, cx: &mut Context<Self>) {
        if let Some(dialog) = self.big_trades_dialog_mut() {
            dialog.message = Some(message);
        }
        cx.notify();
    }

    /// Opens the chart's volume settings; every valid edit previews on the chart.
    pub(super) fn open_volume_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((settings, defaults)) = self.chart.as_ref().map(|chart| {
            let chart = chart.read(cx);
            (chart.volume_settings(), chart.volume_default_colors())
        }) else {
            return;
        };
        let Some(settings) = settings else {
            Self::post_indicator_failure(
                "volume_settings",
                tr!(workspace::STUDY_UNAVAILABLE),
                tr!(workspace::VOLUME_REMOVED),
                cx,
            );
            return;
        };
        let average_length =
            cx.new(|input_cx| InputState::new(window, input_cx).placeholder(tr!(workspace::BARS)));
        average_length.update(cx, |input, input_cx| {
            input.set_value(settings.average.length.to_string(), window, input_cx);
        });
        let subscriptions = vec![preview_on_change(
            &average_length,
            window,
            cx,
            Self::preview_volume_dialog,
        )];
        self.open_indicator_settings_dialog(
            IndicatorSettingsDialog::Volume(VolumeDialogState {
                original: settings.clone(),
                draft: settings,
                defaults,
                average_length,
                color_picker: None,
                menu: None,
                message: None,
                _subscriptions: subscriptions,
            }),
            cx,
        );
    }

    /// Cancel: closes the dialog and restores the settings it opened with.
    pub(super) fn close_volume_dialog(&mut self, cx: &mut Context<Self>) {
        let Some(original) = self.volume_dialog().map(|dialog| dialog.original.clone()) else {
            return;
        };
        self.indicator_settings_dialog = None;
        // Volume removed while the dialog was open has nothing left to restore.
        if let Err(error) = self.apply_volume_settings(original, cx) {
            aeris_observability::diagnostic!("Volume dialog restore skipped: {error}");
        }
        cx.notify();
    }

    /// Shows the dialog's settings on the chart, or why they cannot be shown.
    fn preview_volume_dialog(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = self.volume_dialog() else {
            return;
        };
        let result = volume_dialog_settings(dialog, cx)
            .and_then(|settings| self.apply_volume_settings(settings, cx));
        if let Some(dialog) = self.volume_dialog_mut() {
            dialog.message = result.err();
        }
        cx.notify();
    }

    /// Rebuilds the chart's volume indicator from `settings` when they differ from it.
    fn apply_volume_settings(
        &mut self,
        settings: VolumeSettings,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let Some(chart) = &self.chart else {
            return Err(tr!(workspace::CHART_UNAVAILABLE_DIALOG).to_string());
        };
        let changed = chart.update(cx, |chart, chart_cx| {
            if chart.volume_settings().is_none() {
                return Err(tr!(workspace::VOLUME_REMOVED_DIALOG).to_string());
            }
            if chart.volume_settings().as_ref() == Some(&settings) {
                return Ok(false);
            }
            if !chart.set_volume_settings(settings) {
                return Err(tr!(workspace::CHART_APPLY_SETTINGS_FAILED).to_string());
            }
            chart_cx.notify();
            Ok(true)
        })?;
        if changed {
            self.persistence.mark_dirty();
        }
        Ok(())
    }

    pub(super) fn set_volume_dialog_average_enabled(
        &mut self,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(dialog) = self.volume_dialog_mut()
            && dialog.draft.average.enabled != enabled
        {
            dialog.draft.average.enabled = enabled;
            if !enabled
                && dialog
                    .color_picker
                    .as_ref()
                    .is_some_and(|picker| picker.target == VolumeColorTarget::Average)
            {
                dialog.color_picker = None;
            }
            self.preview_volume_dialog(cx);
        }
    }

    pub(super) fn set_volume_dialog_average_kind(
        &mut self,
        kind: VolumeAverageKind,
        cx: &mut Context<Self>,
    ) {
        if let Some(dialog) = self.volume_dialog_mut()
            && dialog.draft.average.kind != kind
        {
            dialog.draft.average.kind = kind;
            self.preview_volume_dialog(cx);
        }
    }

    pub(super) fn set_volume_dialog_placement(
        &mut self,
        placement: VolumePlacement,
        cx: &mut Context<Self>,
    ) {
        if let Some(dialog) = self.volume_dialog_mut()
            && dialog.draft.placement != placement
        {
            dialog.draft.placement = placement;
            self.preview_volume_dialog(cx);
        }
    }

    pub(super) fn toggle_volume_dialog_color_picker(
        &mut self,
        target: VolumeColorTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(dialog) = self.volume_dialog_mut() else {
            return;
        };
        dialog.menu = None;
        if dialog
            .color_picker
            .as_ref()
            .is_some_and(|picker| picker.target == target)
        {
            dialog.color_picker = None;
        } else {
            let current = target.color(dialog);
            let input = cx.new(|input_cx| InputState::new(window, input_cx));
            input.update(cx, |input, input_cx| {
                input.set_value(current.to_ascii_uppercase(), window, input_cx);
            });
            dialog.color_picker = Some(DialogColorPickerState {
                target,
                input,
                error: None,
            });
        }
        cx.notify();
    }

    pub(super) fn close_volume_dialog_color_picker(&mut self, cx: &mut Context<Self>) {
        if let Some(dialog) = self.volume_dialog_mut()
            && dialog.color_picker.take().is_some()
        {
            cx.notify();
        }
    }

    pub(super) fn set_volume_dialog_color(
        &mut self,
        target: VolumeColorTarget,
        color: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(dialog) = self.volume_dialog_mut() else {
            return;
        };
        let normalized = normalize_hex_color(color);
        if let Some(picker) = &mut dialog.color_picker
            && picker.target == target
        {
            picker.error = normalized
                .is_none()
                .then(|| tr!(workspace::HEX_COLOR_HINT).to_string());
        }
        let Some(color) = normalized else {
            return cx.notify();
        };
        let slot = match target {
            VolumeColorTarget::Up => &mut dialog.draft.up_color,
            VolumeColorTarget::Down => &mut dialog.draft.down_color,
            VolumeColorTarget::Average => &mut dialog.draft.average.color,
        };
        *slot = Some(color);
        self.preview_volume_dialog(cx);
    }

    pub(super) fn reset_volume_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.volume_dialog_mut() else {
            return;
        };
        dialog.draft = VolumeSettings::default();
        dialog.average_length.update(cx, |input, input_cx| {
            input.set_value(
                VolumeSettings::default().average.length.to_string(),
                window,
                input_cx,
            );
        });
        dialog.color_picker = None;
        self.preview_volume_dialog(cx);
    }

    /// Apply: keeps the settings the chart already shows, closing only when they are valid.
    /// Visibility stays with the legend.
    pub(super) fn apply_volume_dialog(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = self.volume_dialog() else {
            return;
        };
        let applied = volume_dialog_settings(dialog, cx)
            .and_then(|settings| self.apply_volume_settings(settings, cx));
        match applied {
            Ok(()) => {
                self.indicator_settings_dialog = None;
                cx.notify();
            }
            Err(message) => self.show_volume_message(message, cx),
        }
    }

    fn show_volume_message(&mut self, message: String, cx: &mut Context<Self>) {
        if let Some(dialog) = self.volume_dialog_mut() {
            dialog.message = Some(message);
        }
        cx.notify();
    }

    /// Removes every runtime study and chart indicator as one undo step.
    pub(super) fn clear_indicators(&mut self, cx: &mut Context<Self>) {
        let shown = self.shown_study_states(None, cx);
        if let Some(chart) = &self.chart {
            chart.update(cx, |chart, _| chart.begin_history_group());
        }
        for study_id in self.studies.removable_ids() {
            match self.market_worker.try_remove_study(study_id) {
                Ok(()) => {
                    self.studies.mark_removing(study_id);
                }
                Err(_) => {
                    Self::post_indicator_failure(
                        "study",
                        tr!(workspace::STUDY_UNAVAILABLE),
                        tr!(workspace::STUDIES_REMOVE_FAILED),
                        cx,
                    );
                }
            }
        }
        let unregistered_removed = self.studies.discard_unregistered();
        let still_shown = self.studies.shown_local_ids();
        let removed = shown
            .into_iter()
            .filter(|study| !still_shown.contains(&study.local_id))
            .collect();
        self.record_runtime_study_edit(false, removed, cx);
        if let Some(chart) = &self.chart {
            chart.update(cx, |chart, chart_cx| {
                if chart.clear_indicators() {
                    chart_cx.notify();
                }
                chart.end_history_group();
            });
        }
        if unregistered_removed {
            self.persistence.mark_dirty();
        }
        self.retain_chart_presentation(cx);
        cx.notify();
    }

    pub(super) fn has_removable_indicators(&self, cx: &App) -> bool {
        self.studies.has_any()
            || self
                .chart
                .as_ref()
                .is_some_and(|chart| chart.read(cx).has_indicators())
    }

    pub(super) fn add_indicator(
        &mut self,
        indicator: ChartIndicator,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(chart) = self.chart.clone() else {
            Self::post_study_failure(tr!(workspace::CHART_DATA_UNAVAILABLE_YET), cx);
            return false;
        };
        if let Some(maximum) = aeris_desktop::account::plan_policy().studies_per_chart
            && chart.read(cx).indicator_states().len() + self.studies.count() >= maximum
        {
            Self::post_study_failure(tr!(workspace::INDICATOR_LIMIT_REACHED), cx);
            return false;
        }
        if runtime_managed_indicator(indicator) {
            if self.current_runtime_series().is_err() {
                Self::post_study_failure(tr!(workspace::CHART_DATA_UNAVAILABLE_FOR_STUDY), cx);
                return false;
            }
            let Some(local_id) = self.studies.allocate_local_id() else {
                Self::post_study_failure(tr!(workspace::STUDY_IDENTITY_EXHAUSTED), cx);
                return false;
            };
            let Some(persisted) = default_runtime_study(local_id, indicator, true) else {
                Self::post_study_failure(tr!(workspace::STUDY_IMPLEMENTATION_UNAVAILABLE), cx);
                return false;
            };
            let state = PendingRuntimeStudyState {
                persisted: persisted.clone(),
                resolved_chart_series: None,
                remove_on_registration: false,
                persist_on_registration: true,
                blocked: false,
            };
            if self.dispatch_runtime_study(state, cx).is_err() {
                Self::post_study_failure(tr!(workspace::STUDY_QUEUE_FAILED), cx);
                return false;
            }
            self.record_runtime_study_edit(true, vec![persisted], cx);
            Self::clear_indicator_failure("study", cx);
            self.persistence.mark_dirty();
            cx.notify();
            return true;
        }
        let result = chart.update(cx, |chart, chart_cx| {
            let result = chart.add_indicator(indicator);
            if result.is_ok() {
                chart_cx.notify();
            }
            result
        });
        if result.is_err() {
            Self::post_study_failure(tr!(workspace::INDICATOR_ADD_FAILED), cx);
            return false;
        }
        Self::clear_indicator_failure("study", cx);
        if indicator == ChartIndicator::Volume {
            Self::clear_indicator_failure("volume_settings", cx);
        }
        self.retain_chart_presentation(cx);
        true
    }

    /// Reports what the header's undo and redo controls may offer for the active chart.
    pub(super) fn chart_history_state(&self, cx: &App) -> ChartHistoryState {
        self.chart
            .as_ref()
            .map_or_else(ChartHistoryState::default, |chart| {
                let chart = chart.read(cx);
                ChartHistoryState {
                    can_undo: chart.can_undo(),
                    can_redo: chart.can_redo(),
                }
            })
    }

    pub(super) fn drawing_toolbar_state(&self, cx: &App) -> DrawingToolbarState {
        self.chart
            .as_ref()
            .map_or_else(DrawingToolbarState::default, |chart| {
                DrawingToolbarState::from_chart(chart.read(cx))
            })
    }
}

mod indicator_templates;
mod study_history;

#[cfg(test)]
mod tests;
