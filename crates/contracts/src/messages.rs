//! Persisted workspace schema: the workspace file's messages, including the instrument and
//! series identities it stores.

/// Persisted split direction for one workspace pane grid.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, prost::Enumeration)]
#[repr(i32)]
pub enum WorkspaceSplitAxis {
    Horizontal = 0,
    Vertical = 1,
}

/// Persisted terminal component kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, prost::Enumeration)]
#[repr(i32)]
pub enum WorkspacePaneKind {
    Chart = 0,
    OrderBook = 1,
    Watchlist = 2,
    OrderEntry = 3,
}

/// Canonical cadence carried by a provider-neutral bar-series identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, prost::Enumeration)]
#[repr(i32)]
pub enum SeriesCadence {
    /// Invalid or absent cadence.
    Unspecified = 0,
    /// Fixed intraday seconds.
    FixedSeconds = 1,
    /// Trades per bar.
    Trades = 2,
    /// Exchange-session days per bar.
    SessionDays = 3,
    /// Calendar weeks per bar.
    CalendarWeeks = 4,
    /// Calendar months per bar.
    CalendarMonths = 5,
}

/// Durable comparison applied to an observed trade price.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, prost::Enumeration)]
#[repr(i32)]
pub enum PriceAlertCondition {
    Crossing = 0,
    CrossingUp = 1,
    CrossingDown = 2,
    GreaterThan = 3,
    LessThan = 4,
}

/// Durable trigger policy for a price alert.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, prost::Enumeration)]
#[repr(i32)]
pub enum PriceAlertFrequency {
    OnlyOnce = 0,
    EveryTime = 1,
}

/// Durable lifecycle state for a price alert line.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, prost::Enumeration)]
#[repr(i32)]
pub enum PriceAlertStatus {
    Active = 0,
    Triggered = 1,
}

/// Durable source kind for one native study dependency.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, prost::Enumeration)]
#[repr(i32)]
pub enum WorkspaceStudyDependencyKind {
    Unspecified = 0,
    CurrentChartSeries = 1,
    ExplicitSeries = 2,
    StudyOutput = 3,
}

/// Durable market stream requested by one native study market dependency.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, prost::Enumeration)]
#[repr(i32)]
pub enum WorkspaceStudyMarketStream {
    Unspecified = 0,
    Bars = 1,
    Trades = 2,
    Quotes = 3,
    Depth = 4,
}

/// Persisted market-scan match mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, prost::Enumeration)]
#[repr(i32)]
pub enum WorkspaceScanMatchMode {
    Unspecified = 0,
    All = 1,
    Any = 2,
}

/// Persisted market-scan comparison.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, prost::Enumeration)]
#[repr(i32)]
pub enum WorkspaceScanComparison {
    Unspecified = 0,
    Above = 1,
    Below = 2,
    CrossesAbove = 3,
    CrossesBelow = 4,
    Between = 5,
}

/// Persisted market-scan operand: a bar value, a study or a typed number.
///
/// Values 7 to 16 named fixed indicators in builds that never shipped; they are retired, so
/// an operand written with one reads as unknown and its scan is dropped.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, prost::Enumeration)]
#[repr(i32)]
pub enum WorkspaceScanOperandKind {
    Unspecified = 0,
    Open = 1,
    High = 2,
    Low = 3,
    Close = 4,
    Volume = 5,
    ChangePercent = 6,
    Number = 17,
    Study = 18,
}

/// Persisted workspace state.
#[derive(Clone, PartialEq, prost::Message)]
pub struct WorkspaceState {
    /// Active provider.
    #[prost(string, tag = "1")]
    pub provider: String,
    /// Active market.
    #[prost(string, tag = "2")]
    pub market: String,
    /// Active chart interval seconds.
    #[prost(uint32, tag = "3")]
    pub interval_seconds: u32,
    /// Watched markets.
    #[prost(string, repeated, tag = "4")]
    pub watchlist: Vec<String>,
    /// Workspace revision.
    #[prost(uint64, tag = "5")]
    pub workspace_revision: u64,
    /// Workspace schema revision.
    #[prost(uint32, tag = "8")]
    pub schema_revision: u32,
    // Tags 6, 7, and 9-13 are permanently retired. They described the deleted
    // former process-lifetime, resource-mode, and hot-history-cache.
    /// Monotonic generation of user-authored workspace composition.
    #[prost(uint64, tag = "14")]
    pub layout_generation: u64,
    /// Selected workspace identity.
    #[prost(uint64, tag = "15")]
    pub active_workspace_id: u64,
    /// Bounded deterministic workspace/tab/pane composition.
    #[prost(message, repeated, tag = "16")]
    pub workspace_tabs: Vec<WorkspaceTabState>,
    /// Bounded user-named chart appearance templates shared by every workspace.
    #[prost(message, repeated, tag = "17")]
    pub chart_settings_templates: Vec<WorkspaceChartSettingsTemplateState>,
    /// Optional user-selected reset/default appearance.
    #[prost(message, optional, tag = "18")]
    pub default_chart_settings: Option<WorkspaceChartSettingsTemplateState>,
    /// Durable provider-neutral instruments shown in the native watchlist.
    #[prost(message, repeated, tag = "19")]
    pub watchlist_entries: Vec<WorkspaceWatchlistEntryState>,
    /// Bounded user-named drawing style templates shared by every chart.
    #[prost(message, repeated, tag = "20")]
    pub drawing_templates: Vec<WorkspaceDrawingTemplateState>,
    /// Bounded library of user-named saved layouts; every workspace tab shows one of them.
    #[prost(message, repeated, tag = "21")]
    pub saved_layouts: Vec<WorkspaceSavedLayoutState>,
    /// Durable shell chrome preferences. Absent before schema 4 folds the legacy
    /// chart-chrome key=value file into the document.
    #[prost(message, optional, tag = "22")]
    pub chart_chrome: Option<WorkspaceChromeState>,
    /// User-named saved screener scans, at most 64. Absent in documents written before scans
    /// existed, which open with none; an invalid scan is dropped alone on load.
    #[prost(message, repeated, tag = "23")]
    pub screener_scans: Vec<WorkspaceScreenerScanState>,
    /// User-named indicator templates shared by every chart, at most 32. Absent in documents
    /// written before indicator templates existed, which open with none.
    #[prost(message, repeated, tag = "24")]
    pub indicator_templates: Vec<WorkspaceIndicatorTemplateState>,
    /// The opt-in local market recording choice. Absent in documents written before
    /// recording existed and whenever nothing is chosen, so recording stays off.
    #[prost(message, optional, tag = "25")]
    pub market_recording: Option<WorkspaceMarketRecordingState>,
    /// Per-drawing-kind last-edited style options used when arming that drawing tool again,
    /// at most one per drawing kind. Absent in older documents, which fall back to Aeris
    /// Charts built-in tool defaults.
    #[prost(message, repeated, tag = "26")]
    pub drawing_tool_defaults: Vec<WorkspaceDrawingToolDefaultState>,
}

/// The instruments the user chose to record and the size cap of every recording together.
#[derive(Clone, PartialEq, Eq, prost::Message)]
pub struct WorkspaceMarketRecordingState {
    /// At most 16 instruments; duplicates and invalid identities are dropped on load.
    #[prost(message, repeated, tag = "1")]
    pub instruments: Vec<WorkspaceRecordedInstrumentState>,
    /// The cap in bytes; zero or a value out of range uses the default cap.
    #[prost(uint64, tag = "2")]
    pub capacity_bytes: u64,
}

/// One recorded instrument by its opaque runtime identities.
#[derive(Clone, PartialEq, Eq, prost::Message)]
pub struct WorkspaceRecordedInstrumentState {
    #[prost(string, tag = "1")]
    pub provider: String,
    #[prost(string, tag = "2")]
    pub instrument_id: String,
    /// The symbol shown for the instrument when it was chosen.
    #[prost(string, tag = "3")]
    pub display_symbol: String,
}

/// One user-named indicator template: every indicator of a chart as it was saved. Applying it
/// replaces a chart's indicators; the chart's footprint presentation is not part of it.
#[derive(Clone, PartialEq, Eq, prost::Message)]
pub struct WorkspaceIndicatorTemplateState {
    #[prost(string, tag = "1")]
    pub name: String,
    /// Host-owned native indicators in creation order.
    #[prost(message, repeated, tag = "2")]
    pub indicators: Vec<WorkspaceChartIndicatorState>,
    /// Native study graph in creation/dependency order.
    #[prost(message, repeated, tag = "3")]
    pub studies: Vec<WorkspaceChartStudyState>,
    /// Order-flow indicators and their settings; the footprint display mode and rows it also
    /// carries are not applied.
    #[prost(message, optional, tag = "4")]
    pub order_flow: Option<WorkspaceOrderFlowSettingsState>,
    /// Starred templates are listed first.
    #[prost(bool, tag = "5")]
    pub favorite: bool,
}

/// One user-named saved screener scan: conditions over one chart interval, evaluated across
/// the most traded markets of the scanning provider.
///
/// Tag 2 held a five-value timeframe enumeration in builds that never shipped; it is retired,
/// so a scan written with it reads without an interval and is dropped.
#[derive(Clone, PartialEq, Eq, prost::Message)]
pub struct WorkspaceScreenerScanState {
    #[prost(string, tag = "1")]
    pub name: String,
    /// The chart interval label (`15m`, `1D`), the stable form a chart pane stores.
    #[prost(string, tag = "6")]
    pub interval: String,
    #[prost(enumeration = "WorkspaceScanMatchMode", tag = "3")]
    pub match_mode: i32,
    /// How many of the most traded markets the scan covers.
    #[prost(uint32, tag = "4")]
    pub universe_limit: u32,
    #[prost(message, repeated, tag = "5")]
    pub conditions: Vec<WorkspaceScanConditionState>,
}

/// One saved scan condition, such as close above SMA(20).
#[derive(Clone, PartialEq, Eq, prost::Message)]
pub struct WorkspaceScanConditionState {
    #[prost(message, optional, tag = "1")]
    pub left: Option<WorkspaceScanOperandState>,
    #[prost(enumeration = "WorkspaceScanComparison", tag = "2")]
    pub comparison: i32,
    /// The compared value, or the lower bound of a between condition.
    #[prost(message, optional, tag = "3")]
    pub right: Option<WorkspaceScanOperandState>,
    /// The upper bound of a between condition; absent for every other comparison.
    #[prost(message, optional, tag = "4")]
    pub upper: Option<WorkspaceScanOperandState>,
}

/// One side of a saved scan condition. Only the fields its kind reads are written.
///
/// Tags 2 to 7 held the fixed indicators' periods, lines and band width in builds that never
/// shipped; they are retired.
#[derive(Clone, PartialEq, Eq, prost::Message)]
pub struct WorkspaceScanOperandState {
    #[prost(enumeration = "WorkspaceScanOperandKind", tag = "1")]
    pub kind: i32,
    /// A typed number, exactly `number_units / 10^number_scale`.
    #[prost(sint64, tag = "8")]
    pub number_units: i64,
    #[prost(uint32, tag = "9")]
    pub number_scale: u32,
    /// The study's Aeris Charts schema name, such as `sma`.
    #[prost(string, tag = "10")]
    pub study: String,
    /// The study's parameters by name; a parameter not stored takes its default.
    #[prost(message, repeated, tag = "11")]
    pub study_parameters: Vec<WorkspaceScanStudyParameterState>,
    /// The line of the study read, such as `signal`.
    #[prost(string, tag = "12")]
    pub study_output: String,
}

/// One parameter of a saved scan study, exactly `units / 10^scale`.
#[derive(Clone, PartialEq, Eq, prost::Message)]
pub struct WorkspaceScanStudyParameterState {
    /// The parameter's Aeris Charts schema name, such as `period`.
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(sint64, tag = "2")]
    pub units: i64,
    #[prost(uint32, tag = "3")]
    pub scale: u32,
}

/// Durable shell chrome that follows the user across charts and workspaces. Enum values are
/// the same stable identifiers the legacy chart-chrome key=value file carried, so the
/// schema 4 fold copies them verbatim and unknown identifiers fall back to the defaults.
#[expect(
    clippy::struct_excessive_bools,
    reason = "Protobuf wire schema mirrors independent persisted UI toggles"
)]
#[derive(Clone, PartialEq, prost::Message)]
pub struct WorkspaceChromeState {
    #[prost(bool, tag = "1")]
    pub indicator_name_labels_visible: bool,
    #[prost(bool, tag = "2")]
    pub indicator_value_labels_visible: bool,
    #[prost(bool, tag = "3")]
    pub indicator_price_lines_visible: bool,
    /// The Aeris Charts chart type identifier, for example `candles`.
    #[prost(string, tag = "4")]
    pub chart_type: String,
    /// Instrument categories the symbol menu searches.
    #[prost(bool, tag = "5")]
    pub symbol_search_futures: bool,
    #[prost(bool, tag = "6")]
    pub symbol_search_equities: bool,
    /// `all`, `provider:<id>` or `exchange:<id>:<code>`.
    #[prost(string, tag = "7")]
    pub symbol_search_scope: String,
    /// `framed` or `frameless`.
    #[prost(string, tag = "8")]
    pub window_frame: String,
    /// The drawing tools sidebar along the left edge of the charts.
    #[prost(bool, tag = "9")]
    pub drawing_toolbar_visible: bool,
    /// Comma-separated drawing kind names and `stamp:` keys, encoded as the legacy file did;
    /// unknown names are skipped so a newer document never fails to load.
    #[prost(string, tag = "10")]
    pub drawing_favorites: String,
    #[prost(bool, tag = "11")]
    pub drawing_favorites_toolbar_visible: bool,
    /// Window-relative logical origin the favorites toolbar was dragged to.
    #[prost(message, optional, tag = "12")]
    pub drawing_favorites_origin: Option<WorkspaceChromePoint>,
    /// `confirm` or `one_click`.
    #[prost(string, tag = "13")]
    pub trading_shortcuts: String,
    /// The Buy / quantity / Sell bar under each chart's symbol legend.
    #[prost(bool, tag = "14")]
    pub chart_trade_buttons_visible: bool,
    /// Window-relative logical origin the selected-drawing toolbar was dragged to.
    #[prost(message, optional, tag = "15")]
    pub drawing_context_toolbar_origin: Option<WorkspaceChromePoint>,
    /// Turns off the window edge glow on a new fill. Stored as an opt-out so documents
    /// written before the glow existed keep it on.
    #[prost(bool, tag = "16")]
    pub fill_glow_off: bool,
    /// The display-language choice: `system` follows the operating system, a language code
    /// pins it. Empty or unknown identifiers follow the system.
    #[prost(string, tag = "17")]
    pub language: String,
    /// Hides every chart drawing at once. Stored as an opt-in so documents written before the
    /// switch existed keep their drawings shown.
    #[prost(bool, tag = "18")]
    pub drawings_hidden: bool,
    /// Comma-separated starred timeframe labels such as `5m,1h`; unknown labels are skipped.
    #[prost(string, tag = "19")]
    pub timeframe_favorites: String,
    /// Comma-separated starred indicator identifiers such as `sma,order_flow.big_trades`;
    /// unknown identifiers are skipped.
    #[prost(string, tag = "20")]
    pub indicator_favorites: String,
    /// The order template the order ticket attaches to its entries, by the trading owner's
    /// identity such as `user-2a`. Empty or any other text keeps the ticket's own bracket.
    #[prost(string, tag = "21")]
    pub order_template: String,
    /// The user's changes to the default command shortcuts, at most one per command. A
    /// command without an entry keeps its default keys.
    #[prost(message, repeated, tag = "22")]
    pub shortcut_overrides: Vec<WorkspaceShortcutOverrideState>,
    // Tag 23 held the retired platform theme preset; documents that still carry it keep it as
    // an unknown field and never read it.
    /// The platform color mode: `light` or `dark`. Empty or unknown identifiers fall back
    /// to dark.
    #[prost(string, tag = "24")]
    pub theme_mode: String,
}

/// One command whose shortcut the user changed.
#[derive(Clone, PartialEq, Eq, prost::Message)]
pub struct WorkspaceShortcutOverrideState {
    /// The command's stable identifier, such as `buy_market`; unknown identifiers are skipped.
    #[prost(string, tag = "1")]
    pub command: String,
    /// The chord that replaces the command's default keys, written `ctrl-alt-shift-<key>`
    /// with GPUI key names. Empty leaves the command without a shortcut; a chord that does
    /// not parse is skipped, so the command keeps its default.
    #[prost(string, tag = "2")]
    pub chord: String,
}

/// A window-relative logical position in the chrome preferences.
#[derive(Clone, Copy, PartialEq, prost::Message)]
pub struct WorkspaceChromePoint {
    #[prost(float, tag = "1")]
    pub x: f32,
    #[prost(float, tag = "2")]
    pub y: f32,
}

/// One user-named saved layout: a pane arrangement plus the drawings of every instrument
/// shown on it, shared by every tab and pane that shows the layout.
#[derive(Clone, PartialEq, Eq, prost::Message)]
pub struct WorkspaceSavedLayoutState {
    /// Stable non-zero identity referenced by `WorkspaceTabState::saved_layout_id`.
    #[prost(uint64, tag = "1")]
    pub layout_id: u64,
    #[prost(string, tag = "2")]
    pub name: String,
    /// Whether every change is written to the saved layout. Off keeps changes in the working
    /// state until an explicit save.
    #[prost(bool, tag = "3")]
    pub autosave: bool,
    #[prost(int64, tag = "4")]
    pub saved_at_unix_ms: i64,
    #[prost(int64, tag = "5")]
    pub last_opened_unix_ms: i64,
    /// Saved pane arrangement. Its panes never carry drawings; those live in tag 7.
    #[prost(message, optional, tag = "6")]
    pub tab: Option<WorkspaceTabState>,
    /// Saved drawings of every instrument shown on the layout, most recently used first.
    #[prost(message, repeated, tag = "7")]
    pub instrument_drawings: Vec<WorkspaceInstrumentDrawingsState>,
}

/// One user-named drawing style template: the Aeris Charts template document of one drawing
/// kind. Aeris Charts validates the document and applies only its style keys.
#[derive(Clone, PartialEq, Eq, prost::Message)]
pub struct WorkspaceDrawingTemplateState {
    /// The Aeris Charts drawing kind wire name, for example `trend_line`.
    #[prost(string, tag = "1")]
    pub kind: String,
    #[prost(string, tag = "2")]
    pub name: String,
    #[prost(string, tag = "3")]
    pub template_json: String,
}

/// The last-edited style options remembered for one Aeris Charts drawing tool kind, applied
/// automatically when the user arms that tool again.
#[derive(Clone, PartialEq, Eq, prost::Message)]
pub struct WorkspaceDrawingToolDefaultState {
    /// The Aeris Charts drawing kind wire name, for example `trend_line`.
    #[prost(string, tag = "1")]
    pub kind: String,
    /// Style-only options JSON object produced by Aeris Charts (non-style keys stripped).
    #[prost(string, tag = "2")]
    pub options_json: String,
}

/// One durable native watchlist row. Live prices remain runtime-owned and are
/// deliberately rebuilt from provider state after restart.
#[derive(Clone, PartialEq, Eq, prost::Message)]
pub struct WorkspaceWatchlistEntryState {
    #[prost(message, optional, tag = "1")]
    pub instrument: Option<InstallProviderInstrument>,
    /// The row's flag as a CSS hex color such as `#335CFF`. Empty means unflagged, which
    /// is also how entries written before flags existed decode.
    #[prost(string, tag = "2")]
    pub flag_color: String,
}

/// One locally persisted chart styling template. The chart type, market data, indicators,
/// drawings, and scale state are deliberately excluded. Tag 2 held the chart type in older
/// templates; it is ignored on decode and must not be reused.
#[derive(Clone, PartialEq, Eq, prost::Message)]
pub struct WorkspaceChartSettingsTemplateState {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(message, optional, tag = "3")]
    pub appearance: Option<WorkspaceChartAppearanceState>,
    #[prost(uint32, tag = "4")]
    pub crosshair_mode: u32,
    /// Persisted IANA display time zone. Empty in legacy workspaces means Etc/UTC.
    #[prost(string, tag = "5")]
    pub time_zone: String,
    /// Whether host-projected position/order management lines are visible. Absent means visible
    /// for legacy templates.
    #[prost(bool, optional, tag = "6")]
    pub show_order_management_lines: Option<bool>,
    /// Whether host-projected execution/fill markers are visible. Absent means hidden.
    #[prost(bool, optional, tag = "7")]
    pub show_execution_marks: Option<bool>,
    /// Whether order and position lines extend to the pane's left edge. Absent means disabled.
    #[prost(bool, optional, tag = "8")]
    pub extend_order_lines_left: Option<bool>,
    /// Which parts of the chart legend show. Absent in legacy templates means all shown.
    #[prost(message, optional, tag = "9")]
    pub legend: Option<WorkspaceChartLegendState>,
}

/// Persisted presentation state for one pane.
#[derive(Clone, PartialEq, Eq, prost::Message)]
pub struct WorkspacePaneState {
    #[prost(uint64, tag = "1")]
    pub pane_id: u64,
    #[prost(uint64, tag = "2")]
    pub consumer_id: u64,
    #[prost(enumeration = "WorkspacePaneKind", tag = "3")]
    pub kind: i32,
    #[prost(message, optional, tag = "4")]
    pub instrument: Option<InstallProviderInstrument>,
    #[prost(message, optional, tag = "5")]
    pub series: Option<SeriesKey>,
    #[prost(sint64, optional, tag = "6")]
    pub viewport_start_unix_nanos: Option<i64>,
    #[prost(sint64, optional, tag = "7")]
    pub viewport_end_unix_nanos: Option<i64>,
    /// Normalized pane size; all panes in a tab sum to 10,000.
    #[prost(uint32, tag = "8")]
    pub size_basis_points: u32,
    /// Per-pane selection/layout generation.
    #[prost(uint64, tag = "9")]
    pub generation: u64,
    /// Durable user-authored chart presentation and drawing state.
    #[prost(message, optional, tag = "10")]
    pub chart: Option<WorkspaceChartState>,
    /// Visible native side-panel components: bit 0 order book, bit 1 watchlist,
    /// bit 2 Time & Sales, bit 3 order entry.
    #[prost(uint32, tag = "11")]
    pub side_panel_visibility: u32,
    /// Side-panel width in logical pixels.
    #[prost(uint32, tag = "12")]
    pub side_panel_width: u32,
    /// Stable `ChartInterval` label. Empty means the legacy `series` cadence must be read.
    #[prost(string, tag = "14")]
    pub interval: String,
    /// Order-book share when both side-panel components are visible.
    #[prost(uint32, tag = "13")]
    pub side_panel_split_basis_points: u32,
    /// The docked order book's chosen columns and highlights. Absent means the defaults:
    /// documents written before it existed, and panes that never changed them, keep their bytes.
    #[prost(message, optional, tag = "15")]
    pub order_book: Option<WorkspaceOrderBookState>,
}

/// Durable presentation choices of one pane's docked order book.
#[derive(Clone, PartialEq, Eq, prost::Message)]
pub struct WorkspaceOrderBookState {
    /// Chosen columns, shown while offered: bit 0 P/L, 1 bid, 2 sell trades, 3 price,
    /// 4 buy trades, 5 ask, 6 orders, 7 queue, 8 delta, 9 volume.
    #[prost(uint32, tag = "1")]
    pub chosen_columns: u32,
    /// Traded-volume imbalance highlight ratio N, read as N:1; 0 turns it off.
    #[prost(uint32, tag = "2")]
    pub imbalance_ratio: u32,
    /// Resting size in whole instrument units from which a level is highlighted; 0 turns it off.
    #[prost(uint32, tag = "3")]
    pub large_lot_quantity: u32,
}

/// Durable chart state owned by one workspace pane.
#[derive(Clone, PartialEq, Eq, prost::Message)]
pub struct WorkspaceChartState {
    /// Stable `Aeris` chart-type identifier.
    #[prost(string, tag = "1")]
    pub chart_type: String,
    /// Drawings of the pane's instrument in workspaces saved before
    /// `instrument_drawings` existed. New saves leave it empty.
    #[prost(string, tag = "2")]
    pub chart_state_json: String,
    /// Host-owned native indicators in stable creation order.
    #[prost(message, repeated, tag = "3")]
    pub indicators: Vec<WorkspaceChartIndicatorState>,
    /// Stable product price-axis customization.
    #[prost(message, optional, tag = "4")]
    pub price_axis: Option<WorkspacePriceAxisState>,
    /// Locks of the legacy `chart_state_json` drawings, keyed by their saved id.
    #[prost(uint32, repeated, tag = "5")]
    pub locked_drawing_ids: Vec<u32>,
    /// Stable Aeris Charts crosshair mode (normal, magnet, hidden, or OHLC magnet).
    #[prost(uint32, tag = "6")]
    pub crosshair_mode: u32,
    /// Bounded host-owned price alerts. Aeris Charts renders these values but does
    /// not evaluate them or deliver operating-system notifications.
    #[prost(message, repeated, tag = "7")]
    pub price_alerts: Vec<WorkspacePriceAlertState>,
    /// Host-owned native study graph in stable creation/dependency order.
    #[prost(message, repeated, tag = "8")]
    pub studies: Vec<WorkspaceChartStudyState>,
    /// Host-owned durable chart appearance. Aeris Charts remains the renderer/state
    /// executor; this stores only product-authored presentation preferences.
    #[prost(message, optional, tag = "9")]
    pub appearance: Option<WorkspaceChartAppearanceState>,
    /// Footprint/CVD/delta and big-trades presentation. The retained trade
    /// tape itself remains runtime-owned and is never persisted here.
    #[prost(message, optional, tag = "10")]
    pub order_flow: Option<WorkspaceOrderFlowSettingsState>,
    /// Host-owned bottom context-panel visibility.
    #[prost(bool, tag = "11")]
    pub context_panel_visible: bool,
    /// Stable host-owned context-panel tab identifier.
    #[prost(uint32, tag = "12")]
    pub context_panel_tab: u32,
    /// Legacy link group (zero unlinked, 1-4 groups A-D) of workspaces saved before
    /// `WorkspaceTabState::chart_sync`; read once to derive the tab's sync, then cleared.
    #[prost(uint32, tag = "13")]
    pub chart_link_group: u32,
    /// Legacy link flags (bit 0 crosshair, bit 1 visible time range) read with
    /// `chart_link_group`.
    #[prost(uint32, tag = "14")]
    pub chart_link_flags: u32,
    /// Logical-pixel height of the bottom context panel; zero (and absent in
    /// older workspaces) uses the default height.
    #[prost(uint32, tag = "15")]
    pub context_panel_height: u32,
    /// Persisted IANA display time zone. Empty in legacy workspaces means Etc/UTC.
    #[prost(string, tag = "16")]
    pub time_zone: String,
    /// Host-only chart trading presentation. Absent in legacy workspaces means visible.
    #[prost(bool, optional, tag = "17")]
    pub show_order_management_lines: Option<bool>,
    /// Host-only execution/fill marker presentation. Absent means hidden.
    #[prost(bool, optional, tag = "18")]
    pub show_execution_marks: Option<bool>,
    /// Chart order and position line extension. Absent means disabled.
    #[prost(bool, optional, tag = "19")]
    pub extend_order_lines_left: Option<bool>,
    /// Which parts of the chart legend show. Absent in legacy workspaces means all shown.
    #[prost(message, optional, tag = "20")]
    pub legend: Option<WorkspaceChartLegendState>,
    /// Drawings of each instrument the pane showed in workspaces saved before saved layouts
    /// owned drawings. Read only to migrate them into the layout; new saves leave it empty.
    #[prost(message, repeated, tag = "21")]
    pub instrument_drawings: Vec<WorkspaceInstrumentDrawingsState>,
    /// Heights the user gave separate chart panes, by pane content. Empty (and absent in older
    /// workspaces) keeps the chart's default pane heights.
    #[prost(message, repeated, tag = "22")]
    pub pane_heights: Vec<WorkspaceChartPaneHeightState>,
    /// The TPO chart type's settings, in the `tpo_*` and value-area fields. Absent (and in
    /// documents written before the TPO became a chart type) restores the TPO defaults.
    #[prost(message, optional, tag = "23")]
    pub tpo: Option<WorkspaceSessionProfileState>,
}

/// The height of one separate chart pane, kept by what the pane shows so a rebuilt chart
/// restores it.
#[derive(Clone, PartialEq, Eq, prost::Message)]
pub struct WorkspaceChartPaneHeightState {
    /// Stable chart-integration pane content identifier, such as `volume` or `study.3`.
    #[prost(string, tag = "1")]
    pub content: String,
    /// The pane's height as a multiple of the main price pane's height, in basis points.
    #[prost(uint32, tag = "2")]
    pub share_basis_points: u32,
}

/// Committed drawings of one instrument, keyed by its stable provider identity so
/// price-anchored drawings never follow a symbol switch onto another market.
#[derive(Clone, PartialEq, Eq, prost::Message)]
pub struct WorkspaceInstrumentDrawingsState {
    #[prost(string, tag = "1")]
    pub provider: String,
    #[prost(string, tag = "2")]
    pub instrument_id: String,
    /// Bounded Aeris Charts semantic drawing document. It contains committed
    /// drawings only, never market history, series, indicator definitions, or
    /// renderer/runtime caches.
    #[prost(string, tag = "3")]
    pub chart_state_json: String,
    /// Locks of workspaces saved before locks were drawing state, keyed by saved drawing id.
    #[prost(uint32, repeated, tag = "4")]
    pub locked_drawing_ids: Vec<u32>,
    /// Stable pane identifier that owns these drawings (`0` for legacy layout-wide entries
    /// written before per-pane drawing scoping).
    #[prost(uint64, tag = "5")]
    pub pane_id: u64,
}

/// Chart legend presentation. Every absent field means shown, and absent `indicators_collapsed`
/// means unfolded.
#[derive(Clone, Copy, PartialEq, Eq, prost::Message)]
pub struct WorkspaceChartLegendState {
    /// The symbol row.
    #[prost(bool, optional, tag = "1")]
    pub show_symbol: Option<bool>,
    /// The symbol row's open, high, low and close readouts.
    #[prost(bool, optional, tag = "2")]
    pub show_symbol_values: Option<bool>,
    /// The rows of indicators, studies and order-flow tools.
    #[prost(bool, optional, tag = "3")]
    pub show_indicators: Option<bool>,
    /// The readouts on those rows.
    #[prost(bool, optional, tag = "4")]
    pub show_indicator_values: Option<bool>,
    /// The exchange logo ahead of the symbol row's title.
    #[prost(bool, optional, tag = "5")]
    pub show_symbol_logo: Option<bool>,
    /// The price pane's indicator rows folded behind the legend toggle. Absent means unfolded.
    #[prost(bool, optional, tag = "6")]
    pub indicators_collapsed: Option<bool>,
}

/// Tags 4 and 5 held the retired footprint trade-bubble toggle and threshold; never reuse them.
#[expect(
    clippy::struct_excessive_bools,
    reason = "Protobuf wire schema mirrors independent persisted UI toggles"
)]
#[derive(Clone, PartialEq, Eq, prost::Message)]
pub struct WorkspaceOrderFlowSettingsState {
    #[prost(uint32, tag = "1")]
    pub display_mode: u32,
    #[prost(bool, tag = "2")]
    pub show_cumulative_delta: bool,
    #[prost(bool, tag = "3")]
    pub show_delta_histogram: bool,
    /// Instrument ticks per footprint row; zero (and absent in older workspaces) is automatic.
    #[prost(uint32, tag = "6")]
    pub ticks_per_row: u32,
    /// Revision 1 records study visibility after CVD and Delta became opt-in indicators.
    /// Older workspaces omit this field and are migrated away from the former default-on panes.
    #[prost(uint32, tag = "7")]
    pub study_visibility_revision: u32,
    /// The big-trades indicator; absent when it is not added, including every workspace saved
    /// before it replaced the footprint trade bubbles.
    #[prost(message, optional, tag = "8")]
    pub big_trades: Option<WorkspaceBigTradesState>,
    /// The current-book bars at the price pane's right edge; absent when the indicator is not
    /// added, otherwise whether it is shown.
    #[prost(bool, optional, tag = "9")]
    pub order_book_depth: Option<bool>,
    /// 0 draws CVD as a line and 1 as candles; absent in older workspaces, which drew lines.
    #[prost(uint32, tag = "10")]
    pub cumulative_delta_style: u32,
    /// CVD reset and colors; absent in older workspaces, which reset each session in the
    /// default colors.
    #[prost(message, optional, tag = "11")]
    pub cumulative_delta: Option<WorkspaceCumulativeDeltaState>,
    /// Delta histogram colors; absent in older workspaces, which drew the default colors.
    #[prost(message, optional, tag = "12")]
    pub delta_histogram: Option<WorkspaceDeltaHistogramState>,
    /// Order-book bar options while tag 9 records the indicator; absent in older workspaces,
    /// which drew the default bars.
    #[prost(message, optional, tag = "13")]
    pub order_book_depth_options: Option<WorkspaceOrderBookDepthState>,
    /// The depth heatmap; absent when the indicator is not added, otherwise whether it is shown.
    #[prost(bool, optional, tag = "14")]
    pub depth_heatmap: Option<bool>,
    /// The open-interest sub-pane; absent when the indicator is not added, otherwise whether it is shown.
    #[prost(bool, optional, tag = "15")]
    pub open_interest: Option<bool>,
    /// Open-interest style and color overrides while tag 15 records the indicator; absent in older
    /// workspaces, which drew candles in the chart's default colors.
    #[prost(message, optional, tag = "16")]
    pub open_interest_options: Option<WorkspaceOpenInterestState>,
    /// The liquidations sub-pane; absent when the indicator is not added, otherwise whether it is shown.
    #[prost(bool, optional, tag = "17")]
    pub liquidations: Option<bool>,
    /// Liquidations style, unit, and color overrides while tag 17 records the indicator; absent in
    /// older workspaces, which default to split USD histograms in theme colors.
    #[prost(message, optional, tag = "18")]
    pub liquidations_options: Option<WorkspaceLiquidationsState>,
    /// The footprint's naked points of control; absent in older workspaces, which drew none.
    #[prost(bool, tag = "19")]
    pub show_naked_pocs: bool,
    /// The footprint's stacked imbalance zones; absent in older workspaces, which drew none.
    #[prost(bool, tag = "20")]
    pub show_stacked_imbalance_zones: bool,
    /// The footprint's unfinished auction marks; absent in older workspaces, which drew none.
    #[prost(bool, tag = "21")]
    pub show_unfinished_auctions: bool,
    /// The four-line bar summary; absent in older workspaces, which drew two lines.
    #[prost(bool, tag = "22")]
    pub show_extended_summary: bool,
    /// Draws only the bars the live trade tape covers; absent in older workspaces, which drew
    /// older bars as candles with an empty row grid.
    #[prost(bool, tag = "23")]
    pub live_only: bool,
}

/// An empty color follows the chart default.
#[derive(Clone, PartialEq, Eq, prost::Message)]
pub struct WorkspaceLiquidationsState {
    /// 0 split, 1 stacked, 2 net.
    #[prost(uint32, tag = "1")]
    pub style: u32,
    /// 0 USD notional, 1 base contracts.
    #[prost(uint32, tag = "2")]
    pub unit: u32,
    #[prost(string, tag = "3")]
    pub long_color: String,
    #[prost(string, tag = "4")]
    pub short_color: String,
}

/// An empty color follows the chart default.
#[derive(Clone, PartialEq, Eq, prost::Message)]
pub struct WorkspaceOpenInterestState {
    /// 0 candles, 1 bars, 2 line, 3 area.
    #[prost(uint32, tag = "1")]
    pub style: u32,
    #[prost(string, tag = "2")]
    pub line_color: String,
    #[prost(string, tag = "3")]
    pub up_color: String,
    #[prost(string, tag = "4")]
    pub down_color: String,
}

/// An empty color follows the chart default.
#[derive(Clone, PartialEq, Eq, prost::Message)]
pub struct WorkspaceCumulativeDeltaState {
    /// 0 resets at each session open, 1 never resets.
    #[prost(uint32, tag = "1")]
    pub reset: u32,
    #[prost(string, tag = "2")]
    pub line_color: String,
    #[prost(string, tag = "3")]
    pub up_color: String,
    #[prost(string, tag = "4")]
    pub down_color: String,
}

/// An empty color follows the order-flow default.
#[derive(Clone, PartialEq, Eq, prost::Message)]
pub struct WorkspaceDeltaHistogramState {
    #[prost(string, tag = "1")]
    pub up_color: String,
    #[prost(string, tag = "2")]
    pub down_color: String,
}

/// An empty color follows the chart's up (bid) or down (ask) color.
#[derive(Clone, PartialEq, Eq, prost::Message)]
pub struct WorkspaceOrderBookDepthState {
    #[prost(uint32, tag = "1")]
    pub levels_per_side: u32,
    /// Logical-pixel length of the largest level's bar.
    #[prost(uint32, tag = "2")]
    pub max_width: u32,
    #[prost(uint32, tag = "3")]
    pub opacity_percent: u32,
    #[prost(bool, tag = "4")]
    pub hide_sizes: bool,
    #[prost(string, tag = "5")]
    pub bid_color: String,
    #[prost(string, tag = "6")]
    pub ask_color: String,
}

#[derive(Clone, PartialEq, Eq, prost::Message)]
pub struct WorkspaceBigTradesState {
    /// 0, 1 and 2 select the weak, medium and strong automatic filter; 3 the fixed minimum.
    #[prost(uint32, tag = "1")]
    pub filter: u32,
    /// Exact IEEE-754 bits of the fixed minimum order volume.
    #[prost(fixed64, tag = "2")]
    pub minimum_volume_bits: u64,
    /// 0 small, 1 medium, 2 large bubbles.
    #[prost(uint32, tag = "3")]
    pub size: u32,
    #[prost(bool, tag = "4")]
    pub show_volume: bool,
    #[prost(bool, tag = "5")]
    pub hidden: bool,
}

/// Durable chart presentation preferences that are independent of market data.
///
/// Colors are stored as bounded CSS strings understood by Aeris Charts. Numeric line
/// widths/styles use integers because current product controls expose discrete
/// professional chart choices rather than arbitrary floating-point values.
#[expect(
    clippy::struct_excessive_bools,
    reason = "Protobuf wire schema mirrors independent persisted UI toggles"
)]
#[derive(Clone, PartialEq, Eq, prost::Message)]
pub struct WorkspaceChartAppearanceState {
    #[prost(bool, tag = "1")]
    pub grid_visible: bool,
    #[prost(string, tag = "2")]
    pub grid_color: String,
    #[prost(uint32, tag = "3")]
    pub grid_style: u32,
    #[prost(string, tag = "4")]
    pub crosshair_color: String,
    #[prost(uint32, tag = "5")]
    pub crosshair_width: u32,
    #[prost(uint32, tag = "6")]
    pub crosshair_style: u32,
    #[prost(string, tag = "7")]
    pub up_color: String,
    #[prost(string, tag = "8")]
    pub down_color: String,
    #[prost(string, tag = "9")]
    pub wick_up_color: String,
    #[prost(string, tag = "10")]
    pub wick_down_color: String,
    #[prost(string, tag = "11")]
    pub border_up_color: String,
    #[prost(string, tag = "12")]
    pub border_down_color: String,
    #[prost(bool, tag = "13")]
    pub wick_visible: bool,
    #[prost(bool, tag = "14")]
    pub border_visible: bool,
    #[prost(bool, tag = "15")]
    pub open_visible: bool,
    #[prost(bool, tag = "16")]
    pub thin_bars: bool,
    #[prost(string, tag = "17")]
    pub line_color: String,
    #[prost(uint32, tag = "18")]
    pub line_width: u32,
    #[prost(uint32, tag = "19")]
    pub line_style: u32,
    #[prost(string, tag = "20")]
    pub area_top_color: String,
    // Tag 21 held an earlier area bottom color whose saved values predate the engine gradient;
    // it stays unused so those values are never read as the current field.
    #[prost(string, tag = "22")]
    pub baseline_top_color: String,
    #[prost(string, tag = "23")]
    pub baseline_bottom_color: String,
    /// Empty in layouts saved before canvas background control existed; restores as theme-following.
    #[prost(string, tag = "24")]
    pub background_color: String,
    /// Empty in layouts saved before canvas text control existed; restores as theme-following.
    #[prost(string, tag = "25")]
    pub text_color: String,
    /// Empty in layouts saved before line, area and baseline colors carried provenance; those
    /// layouts pinned the engine's reported defaults, which restore as default-following.
    #[prost(string, tag = "26")]
    pub area_bottom_color: String,
    /// Whether `crosshair_style` is the user's choice rather than the chart default. Absent in
    /// layouts saved before it existed, which stored the chart's former dashed default as a
    /// plain number.
    #[prost(bool, optional, tag = "27")]
    pub crosshair_style_custom: Option<bool>,
    /// Empty in layouts saved before axis color control existed; restores as theme-following.
    #[prost(string, tag = "28")]
    pub axis_border_color: String,
    /// Empty in layouts saved before axis color control existed; restores as theme-following.
    #[prost(string, tag = "29")]
    pub axis_text_color: String,
    /// Whether the axis border lines are painted. Absent in layouts saved before the choice
    /// existed, which painted them.
    #[prost(bool, optional, tag = "30")]
    pub axis_borders_visible: Option<bool>,
}

/// Durable host-owned state for one native Study Runtime instance.
///
/// `local_id` is a monotonically increasing creation identity stable only
/// inside this chart document. Runtime-assigned `StudyInstanceId` values are
/// deliberately never persisted.
#[derive(Clone, PartialEq, Eq, prost::Message)]
pub struct WorkspaceChartStudyState {
    #[prost(uint64, tag = "1")]
    pub local_id: u64,
    /// Stable SDK implementation identifier such as `builtin.sma`.
    #[prost(string, tag = "2")]
    pub identifier: String,
    /// Version of the implementation's durable settings/dependency contract.
    #[prost(uint32, tag = "3")]
    pub implementation_revision: u32,
    #[prost(message, repeated, tag = "4")]
    pub settings: Vec<WorkspaceStudySettingState>,
    #[prost(message, repeated, tag = "5")]
    pub dependencies: Vec<WorkspaceStudyDependencyState>,
    #[prost(bool, tag = "6")]
    pub visible: bool,
    /// Stable output interface captured for dependency restoration/migration.
    #[prost(string, repeated, tag = "7")]
    pub output_identifiers: Vec<String>,
    /// Output stroke width in CSS px (1-4). Zero, as in layouts saved before this field,
    /// keeps the chart's default width.
    #[prost(uint32, tag = "8")]
    pub line_width: u32,
    /// Output line colors parallel to `output_identifiers`, as CSS strings. Empty, or an empty
    /// entry, keeps the chart's default color for that output.
    #[prost(string, repeated, tag = "9")]
    pub output_colors: Vec<String>,
}

/// Durable static dependency for one native study.
#[derive(Clone, PartialEq, Eq, prost::Message)]
pub struct WorkspaceStudyDependencyState {
    #[prost(enumeration = "WorkspaceStudyDependencyKind", tag = "1")]
    pub kind: i32,
    /// Required only for market dependencies.
    #[prost(enumeration = "WorkspaceStudyMarketStream", repeated, tag = "2")]
    pub streams: Vec<i32>,
    /// Required only for an explicit market series. Current-chart dependencies
    /// intentionally resolve against the pane's current selection at runtime.
    #[prost(message, optional, tag = "3")]
    pub series: Option<SeriesKey>,
    /// Required only for a prior study-output dependency.
    #[prost(uint64, tag = "4")]
    pub study_local_id: u64,
    /// Stable output identifier on `study_local_id`.
    #[prost(string, tag = "5")]
    pub output_identifier: String,
}

/// Durable exact decimal used by a typed native study setting.
#[derive(Clone, PartialEq, Eq, prost::Message)]
pub struct WorkspaceStudyDecimalState {
    #[prost(sint64, tag = "1")]
    pub mantissa: i64,
    #[prost(uint32, tag = "2")]
    pub scale: u32,
}

/// Durable canonical instrument reference used by a semantic Symbol study setting.
#[derive(Clone, PartialEq, Eq, prost::Message)]
pub struct WorkspaceStudySymbolState {
    #[prost(string, tag = "1")]
    pub provider_id: String,
    #[prost(string, tag = "2")]
    pub instrument_id: String,
}

/// Durable semantic Timeframe study setting. Empty `interval` means the current chart period.
#[derive(Clone, PartialEq, Eq, prost::Message)]
pub struct WorkspaceStudyTimeframeState {
    #[prost(string, tag = "1")]
    pub interval: String,
}

/// Durable semantic Session study setting (minutes from midnight in `time_zone`).
#[derive(Clone, PartialEq, Eq, prost::Message)]
pub struct WorkspaceStudySessionState {
    #[prost(uint32, tag = "1")]
    pub start_minute: u32,
    #[prost(uint32, tag = "2")]
    pub end_minute: u32,
    #[prost(string, tag = "3")]
    pub time_zone: String,
}

/// Durable semantic Source study setting (bar field or prior study output by durable `local_id`).
#[derive(Clone, PartialEq, Eq, prost::Message)]
pub struct WorkspaceStudySourceState {
    /// 1=Open, 2=High, 3=Low, 4=Close, 5=Hl2, 6=Hlc3, 7=Ohlc4, 8=Volume, 9=StudyOutput.
    #[prost(uint32, tag = "1")]
    pub kind: u32,
    #[prost(uint64, tag = "2")]
    pub study_local_id: u64,
    #[prost(string, tag = "3")]
    pub output_identifier: String,
}

/// Durable typed setting value for one native study.
#[derive(Clone, PartialEq, Eq, prost::Message)]
pub struct WorkspaceStudySettingState {
    #[prost(string, tag = "1")]
    pub identifier: String,
    #[prost(
        oneof = "workspace_study_setting_state::Value",
        tags = "2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13"
    )]
    pub value: Option<workspace_study_setting_state::Value>,
}

pub mod workspace_study_setting_state {
    /// Exact persisted setting value; the oneof preserves type across upgrades.
    #[derive(Clone, PartialEq, Eq, prost::Oneof)]
    pub enum Value {
        #[prost(bool, tag = "2")]
        Boolean(bool),
        #[prost(sint64, tag = "3")]
        Integer(i64),
        #[prost(message, tag = "4")]
        Decimal(super::WorkspaceStudyDecimalState),
        #[prost(string, tag = "5")]
        Text(String),
        #[prost(string, tag = "6")]
        Choice(String),
        /// Packed 8-bit RGBA color (`0xRRGGBBAA`).
        #[prost(fixed32, tag = "7")]
        Color(u32),
        #[prost(message, tag = "8")]
        Symbol(super::WorkspaceStudySymbolState),
        #[prost(message, tag = "9")]
        Timeframe(super::WorkspaceStudyTimeframeState),
        #[prost(message, tag = "10")]
        Session(super::WorkspaceStudySessionState),
        /// Exact UTC timestamp in Unix nanoseconds.
        #[prost(sint64, tag = "11")]
        Timestamp(i64),
        #[prost(message, tag = "12")]
        Price(super::WorkspaceStudyDecimalState),
        #[prost(message, tag = "13")]
        Source(super::WorkspaceStudySourceState),
    }
}

/// Durable price alert created from a chart crosshair action.
#[derive(Clone, PartialEq, Eq, prost::Message)]
pub struct WorkspacePriceAlertState {
    #[prost(string, tag = "1")]
    pub id: String,
    #[prost(message, optional, tag = "2")]
    pub instrument: Option<InstallProviderInstrument>,
    #[prost(sint64, tag = "3")]
    pub price: i64,
    #[prost(uint32, tag = "4")]
    pub pane_index: u32,
    #[prost(uint32, tag = "5")]
    pub price_scale_side: u32,
    #[prost(enumeration = "PriceAlertCondition", tag = "6")]
    pub condition: i32,
    #[prost(enumeration = "PriceAlertFrequency", tag = "7")]
    pub frequency: i32,
    #[prost(enumeration = "PriceAlertStatus", tag = "8")]
    pub status: i32,
    #[prost(sint64, tag = "9")]
    pub created_at_unix_nanos: i64,
    /// When the alert last triggered, from the runtime's observation; 0 when it never
    /// triggered or triggered before this field existed.
    #[prost(sint64, tag = "10")]
    pub triggered_at_unix_nanos: i64,
}

/// Durable host-owned state for one native indicator instance.
#[derive(Clone, PartialEq, Eq, prost::Message)]
pub struct WorkspaceChartIndicatorState {
    #[prost(string, tag = "1")]
    pub kind: String,
    #[prost(bool, tag = "2")]
    pub visible: bool,
    /// Present only for the volume indicator; absent restores its defaults.
    #[prost(message, optional, tag = "3")]
    pub volume: Option<WorkspaceVolumeSettingsState>,
    /// Present only for the session volume profile indicator (and the TPO indicator of
    /// documents before schema 7); absent restores its defaults.
    #[prost(message, optional, tag = "4")]
    pub session_profile: Option<WorkspaceSessionProfileState>,
}

/// Durable session profile settings. The indicator kind decides which fields apply: the TPO
/// reads the `tpo_*` fields and the session volume profile the profile fields; both read the
/// value area. A value outside its accepted range restores that profile's defaults.
#[derive(Clone, PartialEq, Eq, prost::Message)]
pub struct WorkspaceSessionProfileState {
    /// 0 letters, 1 blocks.
    #[prost(uint32, tag = "1")]
    pub tpo_cells: u32,
    /// Minutes each TPO letter covers.
    #[prost(uint32, tag = "2")]
    pub tpo_period_minutes: u32,
    /// TPO periods from the session open that form the initial balance.
    #[prost(uint32, tag = "3")]
    pub tpo_initial_balance_periods: u32,
    #[prost(uint32, tag = "4")]
    pub value_area_percent: u32,
    /// Trading days merged into one volume profile; 1 draws one profile per session.
    #[prost(uint32, tag = "5")]
    pub sessions_per_profile: u32,
    #[prost(uint32, tag = "6")]
    pub row_count: u32,
    #[prost(bool, tag = "7")]
    pub show_developing: bool,
    #[prost(bool, tag = "8")]
    pub extend_naked_levels: bool,
}

/// Durable volume indicator presentation. Empty colors follow the Aeris Charts defaults.
#[derive(Clone, PartialEq, Eq, prost::Message)]
pub struct WorkspaceVolumeSettingsState {
    #[prost(string, tag = "1")]
    pub up_color: String,
    #[prost(string, tag = "2")]
    pub down_color: String,
    #[prost(bool, tag = "3")]
    pub average_enabled: bool,
    /// 0 simple, 1 exponential moving average.
    #[prost(uint32, tag = "4")]
    pub average_kind: u32,
    #[prost(uint32, tag = "5")]
    pub average_length: u32,
    #[prost(string, tag = "6")]
    pub average_color: String,
    /// 0 over the price pane, 1 in a pane of its own.
    #[prost(uint32, tag = "7")]
    pub placement: u32,
}

/// Durable product price-axis customization for one chart pane.
#[derive(Clone, PartialEq, Eq, prost::Message)]
pub struct WorkspacePriceAxisState {
    #[prost(uint32, tag = "1")]
    pub flags: u32,
    #[prost(uint32, tag = "2")]
    pub mode: u32,
    #[prost(bool, tag = "3")]
    pub left: bool,
    #[prost(uint32, optional, tag = "4")]
    pub precision: Option<u32>,
}

/// Persisted binary split tree for one workspace tab.
///
/// A leaf has a non-zero `pane_id` and no children. A split has `pane_id == 0`,
/// two children, and stores the first child's share in basis points.
#[derive(Clone, PartialEq, Eq, prost::Message)]
pub struct WorkspaceLayoutState {
    #[prost(uint64, tag = "1")]
    pub pane_id: u64,
    #[prost(enumeration = "WorkspaceSplitAxis", tag = "2")]
    pub split_axis: i32,
    #[prost(uint32, tag = "3")]
    pub ratio_basis_points: u32,
    #[prost(message, optional, boxed, tag = "4")]
    pub first: Option<Box<WorkspaceLayoutState>>,
    #[prost(message, optional, boxed, tag = "5")]
    pub second: Option<Box<WorkspaceLayoutState>>,
}

/// Persisted presentation state for one workspace tab.
#[derive(Clone, PartialEq, Eq, prost::Message)]
pub struct WorkspaceTabState {
    #[prost(uint64, tag = "1")]
    pub workspace_id: u64,
    #[prost(string, tag = "2")]
    pub label: String,
    #[prost(enumeration = "WorkspaceSplitAxis", tag = "3")]
    pub split_axis: i32,
    #[prost(message, repeated, tag = "4")]
    pub panes: Vec<WorkspacePaneState>,
    #[prost(uint64, tag = "5")]
    pub active_pane_id: u64,
    #[prost(uint64, tag = "6")]
    pub generation: u64,
    /// Authoritative nested workspace layout. Legacy flat fields remain for migration.
    #[prost(message, optional, tag = "7")]
    pub layout: Option<WorkspaceLayoutState>,
    /// The saved layout the tab shows. Zero in workspaces saved before the layout library.
    #[prost(uint64, tag = "8")]
    pub saved_layout_id: u64,
    /// Changes every chart of the tab shares: bit 0 symbol, bit 1 timeframe, bit 2 crosshair,
    /// bit 3 visible time range. Absent in workspaces saved before it, which derive it from
    /// their panes' legacy link groups.
    #[prost(uint32, optional, tag = "9")]
    pub chart_sync: Option<u32>,
}

/// Provider-neutral identity of one demanded bar series.
#[derive(Clone, PartialEq, Eq, prost::Message)]
pub struct SeriesKey {
    /// Provider identifier.
    #[prost(string, tag = "1")]
    pub provider: String,
    /// Stable canonical instrument identifier.
    #[prost(string, tag = "2")]
    pub instrument_id: String,
    /// Positive value interpreted by `cadence`.
    #[prost(uint32, tag = "3")]
    pub cadence_value: u32,
    /// Canonical series-definition revision.
    #[prost(uint32, tag = "4")]
    pub definition_revision: u32,
    /// Exact entitlement revision used for this series.
    #[prost(string, tag = "5")]
    pub entitlement_id: String,
    /// Cadence kind for the positive `cadence_value`.
    #[prost(enumeration = "SeriesCadence", tag = "6")]
    pub cadence: i32,
}

/// Installs one provider-neutral instrument resolved by an authenticated adapter session.
#[derive(Clone, PartialEq, Eq, prost::Message)]
pub struct InstallProviderInstrument {
    /// Provider identifier.
    #[prost(string, tag = "1")]
    pub provider: String,
    /// Provider session generation that resolved the instrument.
    #[prost(uint64, tag = "2")]
    pub session_generation: u64,
    /// Monotonic user selection generation within the provider session.
    #[prost(uint64, tag = "3")]
    pub selection_generation: u64,
    /// Stable canonical instrument identifier.
    #[prost(string, tag = "4")]
    pub instrument_id: String,
    /// Provider routing symbol. This remains outside hot market publications.
    #[prost(string, tag = "5")]
    pub provider_symbol: String,
    /// Human-readable symbol for presentation metadata.
    #[prost(string, tag = "6")]
    pub display_symbol: String,
    /// Provider venue or exchange identity.
    #[prost(string, tag = "7")]
    pub venue_id: String,
    /// Decimal price scale.
    #[prost(uint32, tag = "8")]
    pub price_scale: u32,
    /// Decimal quantity scale.
    #[prost(uint32, tag = "9")]
    pub quantity_scale: u32,
    /// Exact entitlement revision used for subsequent demand.
    #[prost(string, tag = "10")]
    pub entitlement_id: String,
    /// Authoritative minimum price increment in fixed-point `price_scale`
    /// units. Absent means the provider did not expose a safely usable tick;
    /// consumers must not infer one from decimal precision.
    #[prost(int64, optional, tag = "11")]
    pub price_increment: Option<i64>,
    /// Cold provider contract terms kept behind one allocation.
    #[prost(message, optional, boxed, tag = "12")]
    pub contract_metadata: Option<Box<ProviderContractMetadata>>,
}

/// Provider contract terms and practice order constraints. Absent source terms remain unknown.
#[derive(Clone, PartialEq, Eq, prost::Message)]
pub struct ProviderContractMetadata {
    /// Point value coefficient in explicit `point_value_scale` currency units.
    #[prost(int64, optional, tag = "1")]
    pub point_value: Option<i64>,
    /// Decimal scale for `point_value`; present exactly when point value is present.
    #[prost(uint32, optional, tag = "2")]
    pub point_value_scale: Option<u32>,
    /// Provider-reported settlement currency.
    #[prost(string, optional, tag = "3")]
    pub currency: Option<String>,
    /// Provider-reported contract expiry as an ISO `YYYY-MM-DD` date when available.
    #[prost(string, optional, tag = "4")]
    pub contract_expiry: Option<String>,
    /// Provider-reported first-notice date as ISO `YYYY-MM-DD` when available.
    #[prost(string, optional, tag = "5")]
    pub first_notice_date: Option<String>,
    /// Provider-reported last-trade date as ISO `YYYY-MM-DD` when available.
    #[prost(string, optional, tag = "6")]
    pub last_trade_date: Option<String>,
    /// Provider-reported weekly exchange sessions. Empty means unavailable, never 24x7.
    #[prost(message, repeated, tag = "7")]
    pub session_hours: Vec<ProviderSessionHours>,
    /// Minimum practice order quantity in fixed-point `InstallProviderInstrument.quantity_scale` units.
    #[prost(int64, optional, tag = "8")]
    pub order_quantity_increment: Option<i64>,
    /// Provider-sourced variable tick rule; absent means fixed increment or unknown.
    #[prost(uint32, optional, tag = "9")]
    pub price_significant_figures: Option<u32>,
    /// Maximum price decimals after applying the exchange's size precision.
    #[prost(uint32, optional, tag = "10")]
    pub price_max_decimals: Option<u32>,
    #[prost(enumeration = "ProviderInstrumentClass", optional, tag = "11")]
    pub instrument_class: Option<i32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, prost::Enumeration)]
#[repr(i32)]
pub enum ProviderInstrumentClass {
    Other = 0,
    Equity = 1,
    Option = 2,
    Future = 3,
    ForeignExchange = 4,
    CryptoSpot = 5,
    CryptoPerpetual = 6,
}

/// One provider-reported weekly exchange session segment.
#[derive(Clone, PartialEq, Eq, prost::Message)]
pub struct ProviderSessionHours {
    /// ISO weekday where Monday is 1 and Sunday is 7.
    #[prost(uint32, tag = "1")]
    pub weekday: u32,
    #[prost(uint32, tag = "2")]
    pub open_seconds: u32,
    #[prost(uint32, tag = "3")]
    pub close_seconds: u32,
    /// IANA timezone identity supplied by the provider/reference mapping.
    #[prost(string, tag = "4")]
    pub timezone: String,
}
