//! GPUI entity hosting one authoritative Aeris Charts chart engine and renderer.

use crate::bridge::{ChartBridgeMetrics, ChartDataBridge};
use crate::engine_bridge::{
    ProductPriceBars, ProductSeries, apply_merged_chart_data, apply_product_series_kind,
    apply_product_series_style, chart_data_queue_capacity, install_product_price_series,
    install_product_series, install_replay, price_display_precision, replay_display_precision,
    replay_legend_title, replay_price_divisor, replay_quantity_divisor, sync_chart_language,
};
use crate::provenance::DisplayedProvenance;
use aeris_application::ReplayRecoveryCommand;
#[cfg(any(test, feature = "test-support"))]
use aeris_application::{EmbeddedReplaySource, LoadEmbeddedReplay};
use aeris_application::{
    MarketEventProvenance, ReplaySnapshot, ReplayStreamUpdate, ReplayValidationError,
};
pub use aeris_charts_engine::DrawingKind as ChartDrawingKind;
#[cfg(test)]
use aeris_charts_engine::FinancialThemeColors;
use aeris_charts_engine::{
    AlertCreateRequest, AlertRemoveRequest, AlertSnapshot, ChartEngine, ChartFrame,
    DeltaTooltipOptions, DrawingId, DrawingInterval, DrawingIntervalUnit, FinancialAppearance,
    FinancialLegendIdentity, FinancialLegendRequest, FinancialSeriesColors, HostLegendSeries,
    IndicatorChromeOptions, IndicatorKind, IndicatorPane, InteractionOptions, PriceScaleTarget,
    TradingIntent, TradingSnapshot,
};
pub use aeris_charts_engine::{
    BigTradesFilter, BigTradesIntensity, BigTradesSize, CumulativeDeltaStyle,
    DepthLevel as ChartDepthLevel, LiquidationStyle, OpenInterestStyle,
};
pub use aeris_charts_engine::{
    ExternalStudyCandleBar as ChartStudyCandleBar, ExternalStudyError as ChartStudyOutputError,
    ExternalStudyFill as ChartStudyFill,
    ExternalStudyHorizontalAnchor as ChartStudyHorizontalAnchor,
    ExternalStudyInputRequirements as ChartStudyInputRequirements,
    ExternalStudyInputStream as ChartStudyInputStream,
    ExternalStudyLabelPlacement as ChartStudyLabelPlacement,
    ExternalStudyLabelShape as ChartStudyLabelShape, ExternalStudyLevel as ChartStudyLevel,
    ExternalStudyLineStyle as ChartStudyLineStyle,
    ExternalStudyOutputDescriptor as ChartStudyOutputDescriptor,
    ExternalStudyOutputPresentation as ChartStudyOutputPresentation,
    ExternalStudyPaneTarget as ChartStudyPaneTarget, ExternalStudyPlotKind as ChartStudyPlotKind,
    ExternalStudyPointStyle as ChartStudyPointStyle,
    ExternalStudyScaleTarget as ChartStudyScaleTarget, ExternalStudySceneBox as ChartStudySceneBox,
    ExternalStudySceneCircle as ChartStudySceneCircle,
    ExternalStudySceneDelta as ChartStudySceneDelta,
    ExternalStudySceneLabel as ChartStudySceneLabel, ExternalStudySceneLine as ChartStudySceneLine,
    ExternalStudySceneLineFill as ChartStudySceneLineFill,
    ExternalStudySceneObject as ChartStudySceneObject,
    ExternalStudyScenePolyline as ChartStudyScenePolyline,
    ExternalStudySceneTable as ChartStudySceneTable,
    ExternalStudySceneTableCell as ChartStudySceneTableCell,
    ExternalStudyTablePosition as ChartStudyTablePosition,
    ExternalStudyTextAlign as ChartStudyTextAlign,
    ExternalStudyTextOverflow as ChartStudyTextOverflow,
    ExternalStudyTextSize as ChartStudyTextSize, ExternalStudyTextVAlign as ChartStudyTextVAlign,
    ExternalStudyThresholdRegion as ChartStudyThresholdRegion,
};
use aeris_charts_render::color::Color;
pub use aeris_charts_render::color::Color as ChartColor;
use aeris_charts_render::draw_list::{LineStyle, Prim};
use aeris_charts_render_gpui::backend::measure_text;
use aeris_charts_render_gpui::input::{GpuiChartInput, install_text_metrics};
use aeris_charts_render_gpui::{AerisViewport, GpuiChartRenderer, PreparedAerisFrame};
use aeris_design_system::{
    AerisTheme, ThemeColor, TypographyRole, platform_date_label, platform_font_family,
    platform_font_stack, platform_numeric_font_stack, platform_typography,
};
use aeris_localization::{chart_ui, tr};
use aeris_observability::diagnostic;
use gpui::{
    AnyView, App, Bounds, Context, Entity, FocusHandle, KeyDownEvent, ModifiersChangedEvent,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Render, Rgba, ScrollEvent,
    SharedString, Task, Window, canvas, div, prelude::*, px,
};
use num_traits::ToPrimitive;
use order_flow::{OrderFlowChartState, OrderFlowStudy};
use std::fmt;
#[cfg(feature = "diagnostics")]
use std::time::Instant;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// How often the surface wakes itself so the candle countdown keeps moving.
const CHART_CLOCK_INTERVAL: Duration = Duration::from_secs(1);
const MAXIMUM_SESSION_PLAN_LEVELS: usize = 32;

fn gpui_theme_color(color: ThemeColor) -> Rgba {
    Rgba {
        r: color.red(),
        g: color.green(),
        b: color.blue(),
        a: color.alpha(),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct TimeAxisLabels {
    time_visible: bool,
    seconds_visible: bool,
}

impl TimeAxisLabels {
    const INTRADAY: Self = Self {
        time_visible: true,
        seconds_visible: false,
    };

    fn for_replay(replay: &ReplaySnapshot) -> Self {
        let definition = replay.bar_definition();
        let time_bars = definition.trades_per_bar.is_none() && definition.calendar_months.is_none();
        Self {
            time_visible: definition.trades_per_bar.is_some()
                || (time_bars && definition.interval_seconds < 86_400),
            seconds_visible: time_bars && definition.interval_seconds < 60,
        }
    }

    fn of(engine: &ChartEngine) -> Self {
        Self {
            time_visible: engine.time_visible,
            seconds_visible: engine.seconds_visible,
        }
    }
}

/// Bars a freshly installed market opens on, matching the runtime's visible share of its
/// first history page.
const INITIAL_VISIBLE_BARS: f64 = 600.0;
/// Trading-style breathing room to the right of the newest real bar. Future timestamps are
/// display-only; no candle or volume data is synthesized for these logical slots.
const REAL_TIME_RIGHT_OFFSET_BARS: f64 = 24.0;

/// [`platform_date_label`]'s `DD-MM-YY` in Aeris Charts' `localization.dateFormat` syntax, so the
/// crosshair time label reads dates like every other platform surface.
const PLATFORM_DATE_FORMAT: &str = "dd-MM-yy";

fn apply_platform_chrome_contract(engine: &mut ChartEngine, labels: TimeAxisLabels) {
    let options = serde_json::json!({
        "layout": {
            "fontFamily": platform_numeric_font_stack(),
            "fontWeight": platform_typography().weight(TypographyRole::Normal),
        },
        "localization": {
            "dateFormat": PLATFORM_DATE_FORMAT,
        },
        "watermark": {
            "fontFamily": platform_font_stack(),
        },
        "timeScale": {
            "timeVisible": labels.time_visible,
            "secondsVisible": labels.seconds_visible,
        },
    })
    .to_string();
    engine
        .apply_options(&options)
        .expect("the platform text options derived from platform.css are valid");
}

/// The per-series engine contract a market snapshot implies: axis label precision and the
/// interval drawings test their timeframe visibility against.
fn apply_replay_contract(engine: &mut ChartEngine, replay: &ReplaySnapshot) {
    apply_platform_chrome_contract(engine, TimeAxisLabels::for_replay(replay));
    engine.set_drawing_interval(drawing_interval(replay));
    engine.set_sync_price_key(Some(replay.instrument().instrument_id.as_str().to_owned()));
}

/// The bar cadence in the largest whole unit, so a 60-minute series matches a drawing's
/// "1 hour" visibility the way traders name the interval.
fn drawing_interval(replay: &ReplaySnapshot) -> Option<DrawingInterval> {
    let definition = replay.bar_definition();
    bar_drawing_interval(
        definition.trades_per_bar,
        definition.calendar_months,
        definition.interval_seconds,
    )
}

/// A bar's span in the largest unit that divides it evenly, the form Aeris Charts matches
/// against a drawing's interval visibility.
fn bar_drawing_interval(
    trades_per_bar: Option<u32>,
    calendar_months: Option<u32>,
    seconds: u32,
) -> Option<DrawingInterval> {
    let interval = |unit, value: u32| DrawingInterval {
        unit,
        value: f64::from(value),
    };
    if let Some(trades) = trades_per_bar.filter(|&trades| trades > 0) {
        return Some(interval(DrawingIntervalUnit::Ticks, trades));
    }
    if let Some(months) = calendar_months.filter(|&months| months > 0) {
        return Some(interval(DrawingIntervalUnit::Months, months));
    }
    if seconds == 0 {
        return None;
    }
    let (unit, value) = [
        (DrawingIntervalUnit::Weeks, 604_800),
        (DrawingIntervalUnit::Days, 86_400),
        (DrawingIntervalUnit::Hours, 3_600),
        (DrawingIntervalUnit::Minutes, 60),
    ]
    .into_iter()
    .find(|&(_, unit_seconds)| seconds.is_multiple_of(unit_seconds))
    .map_or(
        (DrawingIntervalUnit::Seconds, seconds),
        |(unit, unit_seconds)| (unit, seconds / unit_seconds),
    );
    Some(interval(unit, value))
}

/// Terminal interaction policy: the reference defaults plus wheel zoom over a price axis, which
/// traders expect from professional platforms.
fn apply_platform_interaction(engine: &mut ChartEngine) {
    engine.set_interaction_options(InteractionOptions {
        price_axis_wheel_zoom: true,
        ..InteractionOptions::default()
    });
}

fn apply_replay_time_scale_defaults(engine: &mut ChartEngine, replay: &ReplaySnapshot) {
    let definition = replay.bar_definition();
    let right_offset = if definition.interval_seconds > 0
        && definition.trades_per_bar.is_none()
        && definition.calendar_months.is_none()
    {
        REAL_TIME_RIGHT_OFFSET_BARS
    } else {
        0.0
    };
    let options = serde_json::json!({ "timeScale": { "rightOffset": right_offset } }).to_string();
    engine
        .apply_options(&options)
        .expect("the platform time-scale defaults are valid");
}

/// A native indicator supported by the chart's current OHLCV data bridge.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ChartIndicator {
    Volume,
    Vwap,
    Sma,
    Ema,
    Bollinger,
    Rsi,
    Macd,
    Stochastic,
    Atr,
    VolumeProfile,
    /// A volume profile per trading session, or per composite of sessions.
    SessionVolumeProfile,
    /// An Aeris Charts built-in study beyond the legacy native catalog.
    Builtin(BuiltinIndicator),
}

/// Host-portable state for one indicator instance on a chart surface.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChartIndicatorState {
    pub indicator: ChartIndicator,
    pub visible: bool,
    /// The volume indicator's settings; `None` for every other indicator, and restores the
    /// volume defaults.
    pub volume: Option<VolumeSettings>,
    /// A session profile's settings; `None` for every other indicator, and restores the
    /// profile's defaults.
    pub session_profile: Option<SessionProfileSettings>,
}

impl ChartIndicator {
    /// All indicators that can be calculated truthfully from the installed OHLC columns.
    pub const ALL: [Self; 11] = [
        Self::Volume,
        Self::Vwap,
        Self::Sma,
        Self::Ema,
        Self::Bollinger,
        Self::Rsi,
        Self::Macd,
        Self::Stochastic,
        Self::Atr,
        Self::VolumeProfile,
        Self::SessionVolumeProfile,
    ];

    /// Distinct indicator kinds a chart can hold: the legacy catalog plus every built-in.
    pub const CATALOG_LEN: usize = Self::ALL.len() + BuiltinIndicator::ALL.len();

    /// Returns the durable workspace identifier for this indicator kind.
    #[must_use]
    pub const fn identifier(self) -> &'static str {
        match self {
            Self::Volume => "volume",
            Self::Vwap => "vwap",
            Self::Sma => "sma",
            Self::Ema => "ema",
            Self::Bollinger => "bollinger",
            Self::Rsi => "rsi",
            Self::Macd => "macd",
            Self::Stochastic => "stochastic",
            Self::Atr => "atr",
            Self::VolumeProfile => "volume_profile",
            Self::SessionVolumeProfile => "session_volume_profile",
            Self::Builtin(indicator) => indicator.identifier(),
        }
    }

    /// Parses a durable workspace indicator identifier.
    #[must_use]
    pub fn from_identifier(value: &str) -> Option<Self> {
        Some(match value {
            "volume" => Self::Volume,
            "vwap" => Self::Vwap,
            "sma" => Self::Sma,
            "ema" => Self::Ema,
            "bollinger" => Self::Bollinger,
            "rsi" => Self::Rsi,
            "macd" => Self::Macd,
            "stochastic" => Self::Stochastic,
            "atr" => Self::Atr,
            "volume_profile" => Self::VolumeProfile,
            "session_volume_profile" => Self::SessionVolumeProfile,
            _ => return BuiltinIndicator::from_identifier(value).map(Self::Builtin),
        })
    }

    /// Returns the user-facing legacy catalog label.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Volume => tr!(chart_ui::INDICATOR_VOLUME),
            Self::Vwap => tr!(chart_ui::INDICATOR_VWAP),
            Self::Sma => tr!(chart_ui::INDICATOR_SMA),
            Self::Ema => tr!(chart_ui::INDICATOR_EMA),
            Self::Bollinger => tr!(chart_ui::INDICATOR_BOLLINGER),
            Self::Rsi => tr!(chart_ui::INDICATOR_RSI),
            Self::Macd => tr!(chart_ui::INDICATOR_MACD),
            Self::Stochastic => tr!(chart_ui::INDICATOR_STOCHASTIC),
            Self::Atr => tr!(chart_ui::INDICATOR_ATR),
            Self::VolumeProfile => tr!(chart_ui::INDICATOR_VOLUME_PROFILE),
            Self::SessionVolumeProfile => tr!(chart_ui::INDICATOR_SESSION_VOLUME_PROFILE),
            Self::Builtin(indicator) => indicator.label(),
        }
    }

    /// Returns the fixed parameters shown by the legacy indicator catalog.
    #[must_use]
    pub fn parameters(self) -> &'static str {
        match self {
            Self::Volume => tr!(chart_ui::PARAMS_VOLUME),
            Self::Vwap => tr!(chart_ui::PARAMS_SESSION_ANCHORED),
            Self::Sma | Self::Ema => tr!(chart_ui::PARAMS_PERIOD_20),
            Self::Bollinger => tr!(chart_ui::PARAMS_PERIOD_20_DEVIATION_2),
            Self::Rsi | Self::Atr => tr!(chart_ui::PARAMS_PERIOD_14),
            Self::Macd => tr!(chart_ui::PARAMS_MACD),
            Self::Stochastic => tr!(chart_ui::PARAMS_STOCHASTIC),
            Self::VolumeProfile => tr!(chart_ui::PARAMS_VOLUME_PROFILE),
            Self::SessionVolumeProfile => tr!(chart_ui::PARAMS_SESSION_VOLUME_PROFILE),
            Self::Builtin(indicator) => indicator.parameters(),
        }
    }

    fn from_engine_kind(kind: &IndicatorKind) -> Option<Self> {
        Some(match kind {
            IndicatorKind::Vwap => Self::Vwap,
            IndicatorKind::Sma { .. } => Self::Sma,
            IndicatorKind::Ema { .. } => Self::Ema,
            IndicatorKind::Bollinger { .. } => Self::Bollinger,
            IndicatorKind::Rsi { .. } => Self::Rsi,
            IndicatorKind::Macd { .. } => Self::Macd,
            IndicatorKind::Stochastic { .. } => Self::Stochastic,
            IndicatorKind::Atr { .. } => Self::Atr,
            _ => return BuiltinIndicator::from_engine_kind(kind).map(Self::Builtin),
        })
    }

    fn engine_kind(self) -> Option<IndicatorKind> {
        Some(match self {
            Self::Volume | Self::VolumeProfile | Self::SessionVolumeProfile => {
                return None;
            }
            Self::Vwap => IndicatorKind::Vwap,
            Self::Sma => IndicatorKind::Sma { period: 20 },
            Self::Ema => IndicatorKind::Ema { period: 20 },
            Self::Bollinger => IndicatorKind::Bollinger {
                period: 20,
                deviation: 2.0,
            },
            Self::Rsi => IndicatorKind::Rsi { period: 14 },
            Self::Macd => IndicatorKind::Macd {
                fast: 12,
                slow: 26,
                signal: 9,
            },
            Self::Stochastic => IndicatorKind::Stochastic {
                k_period: 14,
                d_period: 3,
            },
            Self::Atr => IndicatorKind::Atr { period: 14 },
            Self::Builtin(indicator) => return indicator.engine_kind(),
        })
    }
}

/// Failure to create a native indicator on the chart's primary series.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChartIndicatorError {
    MarketDataUnavailable,
    CreationRejected(ChartIndicator),
}

impl fmt::Display for ChartIndicatorError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MarketDataUnavailable => {
                formatter.write_str("an indicator requires installed chart market data")
            }
            Self::CreationRejected(indicator) => {
                write!(
                    formatter,
                    "Aeris Charts rejected the {} indicator",
                    indicator.label()
                )
            }
        }
    }
}

impl std::error::Error for ChartIndicatorError {}

/// Product-owned price-series presentation forwarded to Aeris Charts `SeriesKind`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ChartType {
    #[default]
    Candles,
    /// Candles with both bodies hollow.
    HollowCandles,
    /// Candles with hollow bullish bodies and solid bearish ones.
    HollowCandlesBullish,
    /// Candles with hollow bearish bodies and solid bullish ones.
    HollowCandlesBearish,
    /// Candles drawn from Aeris Charts' Heikin Ashi projection of the raw bars; prices,
    /// legend values and trading still read the raw bars.
    HeikinAshi,
    Footprint,
    /// Aeris Charts' market profile series: the product bars drawn as one TPO profile per
    /// trading session of the instrument's calendar, in place of candles.
    Tpo,
    Bars,
    Line,
    LineWithMarkers,
    Area,
    Baseline,
    BrushableArea,
}

/// Renderer-neutral footprint variants persisted by the host.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FootprintDisplayMode {
    BidAsk,
    Total,
    Delta,
    #[default]
    ProfileInBar,
    VolumeLadder,
    HorizontalImbalance,
    BidAskHistogram,
}

/// Rightward extensions drawn behind footprint clusters (naked POCs, stacked imbalance zones,
/// and unfinished auctions).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FootprintExtensions {
    /// Extend untested completed footprint bar POCs rightward until price revisits them.
    pub show_naked_pocs: bool,
    /// Extend stacked bid/ask imbalance runs rightward as translucent S/R zones until tested.
    pub show_stacked_imbalance_zones: bool,
    /// Mark and extend unfinished auctions at bar extremes until revisited.
    pub show_unfinished_auctions: bool,
}

/// Durable order-flow presentation settings. Market data and aggregation remain runtime-owned.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OrderFlowSettings {
    pub display_mode: FootprintDisplayMode,
    pub show_cumulative_delta: bool,
    pub cumulative_delta: CumulativeDeltaSettings,
    pub show_delta_histogram: bool,
    pub delta_histogram: DeltaHistogramSettings,
    /// Big-trades bubbles over the price series; `None` while the indicator is not added.
    pub big_trades: Option<BigTradesSettings>,
    /// Current-book bars at the price pane's right edge; `None` while the indicator is not
    /// added.
    pub order_book_depth: Option<OrderBookDepthSettings>,
    /// Recorded resting-book history drawn as a price by time heatmap under the price series;
    /// `None` while the indicator is not added.
    pub depth_heatmap: Option<DepthHeatmapSettings>,
    /// Historical and live open-interest sub-pane; `None` while the indicator is not added.
    pub open_interest: Option<OpenInterestSettings>,
    /// Bar-aligned long/short liquidations sub-pane; `None` while the indicator is not added.
    pub liquidations: Option<LiquidationsSettings>,
    /// Instrument ticks per footprint row. Zero selects an automatic row size from recent bar
    /// ranges so cells stay legible on every timeframe.
    pub ticks_per_row: u32,
    /// Rightward footprint extensions (naked POCs, stacked imbalance zones, unfinished auctions).
    pub footprint_extensions: FootprintExtensions,
    /// Expand the per-bar footprint summary footer from 2 lines (`Δ`, `V`) to 4 lines (`Δ`, `Δ%`, `V`, `Σ`).
    pub show_extended_summary: bool,
}

impl Default for OrderFlowSettings {
    fn default() -> Self {
        Self {
            display_mode: FootprintDisplayMode::ProfileInBar,
            show_cumulative_delta: false,
            cumulative_delta: CumulativeDeltaSettings::default(),
            show_delta_histogram: false,
            delta_histogram: DeltaHistogramSettings::default(),
            big_trades: None,
            order_book_depth: None,
            depth_heatmap: None,
            open_interest: None,
            liquidations: None,
            ticks_per_row: 0,
            footprint_extensions: FootprintExtensions::default(),
            show_extended_summary: false,
        }
    }
}

/// Where the cumulative delta starts again from zero.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum CumulativeDeltaReset {
    /// At each trading session open.
    #[default]
    Session,
    /// Never: the delta accumulates across every bar on the chart.
    Continuous,
}

/// Durable CVD study settings. A color left at `None` follows the chart default: the series
/// line color for lines and the chart's up and down colors for candles.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CumulativeDeltaSettings {
    pub style: CumulativeDeltaStyle,
    pub reset: CumulativeDeltaReset,
    pub line_color: Option<ChartColor>,
    pub up_color: Option<ChartColor>,
    pub down_color: Option<ChartColor>,
}

/// Durable delta histogram settings. A color left at `None` follows the order-flow buy (positive)
/// and sell (negative) colors.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DeltaHistogramSettings {
    pub up_color: Option<ChartColor>,
    pub down_color: Option<ChartColor>,
}

/// Durable order-book indicator settings. A color left at `None` follows the platform
/// `--book-bid-fill` (bid) and `--book-ask-fill` (ask) tokens, which already carry their mix
/// strength, so the default opacity leaves them unchanged.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OrderBookDepthSettings {
    pub visible: bool,
    pub levels_per_side: u16,
    /// Length in logical pixels of the largest level's bar; every other bar scales against it.
    pub max_width: u16,
    pub opacity_percent: u8,
    pub show_sizes: bool,
    pub bid_color: Option<ChartColor>,
    pub ask_color: Option<ChartColor>,
}

impl OrderBookDepthSettings {
    /// Book levels drawn on each side the settings accept.
    pub const LEVELS_PER_SIDE: std::ops::RangeInclusive<u16> = 1..=1_024;
    /// Largest-bar lengths the settings accept, in logical pixels.
    pub const MAX_WIDTHS: std::ops::RangeInclusive<u16> = 20..=400;
    /// Bar opacities the settings accept, in percent.
    pub const OPACITY_PERCENTS: std::ops::RangeInclusive<u8> = 10..=100;

    /// Whether every bounded value is inside its accepted range.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        Self::LEVELS_PER_SIDE.contains(&self.levels_per_side)
            && Self::MAX_WIDTHS.contains(&self.max_width)
            && Self::OPACITY_PERCENTS.contains(&self.opacity_percent)
    }
}

impl Default for OrderBookDepthSettings {
    fn default() -> Self {
        Self {
            visible: true,
            levels_per_side: 200,
            max_width: 120,
            opacity_percent: 100,
            show_sizes: true,
            bid_color: None,
            ask_color: None,
        }
    }
}

/// Durable depth heatmap settings. Aeris Charts draws the recorded book in the chart's up (bid)
/// and down (ask) colors.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DepthHeatmapSettings {
    pub visible: bool,
}

impl Default for DepthHeatmapSettings {
    fn default() -> Self {
        Self { visible: true }
    }
}

/// Durable open-interest sub-pane settings. A color left at `None` follows the chart default:
/// the chart's bullish/bearish colors for candles and bars, and the default line color for line
/// and area.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OpenInterestSettings {
    pub visible: bool,
    pub style: OpenInterestStyle,
    pub line_color: Option<ChartColor>,
    pub up_color: Option<ChartColor>,
    pub down_color: Option<ChartColor>,
}

impl Default for OpenInterestSettings {
    fn default() -> Self {
        Self {
            visible: true,
            style: OpenInterestStyle::Line,
            line_color: None,
            up_color: None,
            down_color: None,
        }
    }
}

/// Volume unit displayed by the Liquidations sub-pane.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum LiquidationUnit {
    /// Quote USD notional liquidated (`contracts * price`).
    #[default]
    Usd,
    /// Base-asset contracts liquidated.
    Contracts,
}

/// Durable liquidations sub-pane settings. Unset colors follow the active chart theme:
/// bullish/up for short liquidations (forced buys) and bearish/down for long liquidations
/// (forced sells).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LiquidationsSettings {
    pub visible: bool,
    pub style: LiquidationStyle,
    pub unit: LiquidationUnit,
    pub long_color: Option<ChartColor>,
    pub short_color: Option<ChartColor>,
}

impl Default for LiquidationsSettings {
    fn default() -> Self {
        Self {
            visible: true,
            style: LiquidationStyle::Split,
            unit: LiquidationUnit::Usd,
            long_color: None,
            short_color: None,
        }
    }
}

/// The colors order-flow indicators draw where their settings leave a color unset, as
/// `#RRGGBB` or `#RRGGBBAA` for the color picker.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OrderFlowDefaultColors {
    pub cumulative_delta_line: String,
    /// The chart's up color: rising CVD candles and order-book bids.
    pub bullish: String,
    /// The chart's down color: falling CVD candles and order-book asks.
    pub bearish: String,
    pub delta_positive: String,
    pub delta_negative: String,
}

/// Durable big-trades indicator settings. Aeris Charts rebuilds and filters the orders; the
/// bubble colors always follow the platform theme tokens.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BigTradesSettings {
    pub filter: BigTradesFilter,
    pub size: BigTradesSize,
    pub show_volume: bool,
    pub visible: bool,
}

impl Default for BigTradesSettings {
    fn default() -> Self {
        let defaults = aeris_charts_engine::BigTradesOptions::default();
        Self {
            filter: defaults.filter,
            size: defaults.size,
            show_volume: defaults.show_volume,
            visible: defaults.visible,
        }
    }
}

/// Durable volume indicator settings. Aeris Charts computes and draws the columns and their
/// moving average; a color left at `None` follows the Aeris Charts default.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct VolumeSettings {
    pub up_color: Option<String>,
    pub down_color: Option<String>,
    pub average: VolumeAverageSettings,
    pub placement: VolumePlacement,
}

/// The moving average drawn over the volume columns.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VolumeAverageSettings {
    pub enabled: bool,
    pub kind: VolumeAverageKind,
    pub length: u16,
    pub color: Option<String>,
}

impl Default for VolumeAverageSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            kind: VolumeAverageKind::Simple,
            length: 20,
            color: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum VolumeAverageKind {
    #[default]
    Simple,
    Exponential,
}

/// Where the volume columns draw.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum VolumePlacement {
    /// Along the bottom of the price pane, without a scale of their own.
    PricePane,
    /// In a pane of their own below the price pane.
    #[default]
    OwnPane,
}

impl VolumeSettings {
    /// Average lengths the settings accept, in bars.
    pub const AVERAGE_LENGTHS: std::ops::RangeInclusive<u16> = 1..=500;

    /// The rising-bar column color as drawn, as `#RRGGBB` or `#RRGGBBAA`.
    #[must_use]
    pub fn effective_up_color(&self, defaults: &VolumeDefaultColors) -> String {
        self.up_color.clone().unwrap_or_else(|| defaults.up.clone())
    }

    /// The falling-bar column color as drawn, as `#RRGGBB` or `#RRGGBBAA`.
    #[must_use]
    pub fn effective_down_color(&self, defaults: &VolumeDefaultColors) -> String {
        self.down_color
            .clone()
            .unwrap_or_else(|| defaults.down.clone())
    }

    /// The moving-average line color as drawn, as `#RRGGBB` or `#RRGGBBAA`.
    #[must_use]
    pub fn effective_average_color(&self, defaults: &VolumeDefaultColors) -> String {
        self.average
            .color
            .clone()
            .unwrap_or_else(|| defaults.average.clone())
    }
}

/// The colors the volume indicator draws where its settings leave a color unset, as
/// `#RRGGBB` or `#RRGGBBAA` for the color picker.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VolumeDefaultColors {
    pub up: String,
    pub down: String,
    pub average: String,
}

/// A chart color as `#RRGGBB`, or `#RRGGBBAA` when it is translucent.
#[must_use]
pub fn chart_color_hex(color: Color) -> String {
    if color.a() == u8::MAX {
        format!("#{:02X}{:02X}{:02X}", color.r(), color.g(), color.b())
    } else {
        format!(
            "#{:02X}{:02X}{:02X}{:02X}",
            color.r(),
            color.g(),
            color.b(),
            color.a()
        )
    }
}

/// A chart settings request (a legend settings control or a drawing double-click) the host
/// answers by opening that item's settings dialog.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChartSettingsRequest {
    /// One runtime-managed study, by its runtime study identity.
    Study(u64),
    BigTrades,
    Volume,
    CumulativeDelta,
    DeltaHistogram,
    OrderBookDepth,
    OpenInterest,
    Liquidations,
    SessionProfile(SessionProfileKind),
    /// One drawing, by its Aeris Charts identity.
    Drawing(DrawingId),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum OrderFlowAggregation {
    TimeMicros(u64),
    Trades(u32),
    Volume(f64),
}

#[derive(Clone, Debug, PartialEq)]
pub struct OrderFlowTrade {
    pub ingestion_ordinal: u64,
    pub timestamp_micros: i64,
    pub price: f64,
    pub volume: f64,
    pub aggressor: aeris_charts_engine::AggressorSide,
    /// Exchange trading session of the print. Session CVD resets and the footprint's session
    /// history budget follow it; `None` treats the tape as one continuous session.
    pub session_id: Option<u64>,
}

/// How one incremental tape publication applies to the chart's order-flow
/// stream. The pane's order-flow presenter owns continuity: the runtime's
/// `Reset` arrives as a covering window, an `Append` as only its new prints.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OrderFlowTapeChange {
    /// Install the covering retained window, replacing the span it covers.
    ReplaceWindow,
    /// Extend the installed window with prints newer than every applied print.
    Append,
}

/// Why one order-flow tape apply failed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum OrderFlowApplyError {
    /// An append arrived before this stream's covering window was installed
    /// (or after its price increment changed); resend the covering window.
    AwaitingCoveringWindow,
    /// Identity, fixed-point or engine failure; the tape was not applied.
    Failed(String),
}

impl std::fmt::Display for OrderFlowApplyError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AwaitingCoveringWindow => {
                formatter.write_str("order-flow append awaits its covering window")
            }
            Self::Failed(error) => formatter.write_str(error),
        }
    }
}

impl std::error::Error for OrderFlowApplyError {}

/// Why order-flow settings were refused; the chart keeps its current settings.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InvalidOrderFlowSettings {
    /// A fixed big-trades minimum volume is not finite and positive.
    BigTradesMinimumVolume,
    /// Order-book depth settings are out of range.
    OrderBookDepth,
}

impl std::fmt::Display for InvalidOrderFlowSettings {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::BigTradesMinimumVolume => "big-trades minimum volume must be finite and positive",
            Self::OrderBookDepth => "order-book settings are out of range",
        })
    }
}

impl std::error::Error for InvalidOrderFlowSettings {}

/// Aeris Charts-owned typed financial appearance, re-exported under the Terminal API name.
pub type ChartAppearanceSettings = FinancialAppearance;
/// The painted primary-series colors, in the hex form [`AerisChartView::series_colors`] returns.
pub type ChartSeriesColors = FinancialSeriesColors;

/// Which parts of the chart legend show. Presentation only: hiding a legend never hides the
/// series or indicator it describes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[allow(clippy::struct_excessive_bools)] // Independent legend toggles.
pub struct ChartLegendOptions {
    /// The symbol row.
    pub symbol: bool,
    /// The symbol row's open, high, low and close readouts.
    pub symbol_values: bool,
    /// The host's symbol mark, such as the exchange logo, ahead of the symbol row's title.
    pub symbol_logo: bool,
    /// The rows of indicators, studies and order-flow tools.
    pub indicators: bool,
    /// The readouts on those rows.
    pub indicator_values: bool,
    /// The price pane's indicator rows folded behind the legend's collapse toggle.
    pub indicators_collapsed: bool,
}

impl Default for ChartLegendOptions {
    fn default() -> Self {
        Self {
            symbol: true,
            symbol_values: true,
            symbol_logo: true,
            indicators: true,
            indicator_values: true,
            indicators_collapsed: false,
        }
    }
}

/// `appearance` with its chart-canvas fields taken from `canvas`; every series field is kept.
fn with_canvas_of(
    mut appearance: ChartAppearanceSettings,
    canvas: &ChartAppearanceSettings,
) -> ChartAppearanceSettings {
    appearance
        .background_color
        .clone_from(&canvas.background_color);
    appearance.text_color.clone_from(&canvas.text_color);
    appearance.grid_visible = canvas.grid_visible;
    appearance.grid_color.clone_from(&canvas.grid_color);
    appearance.grid_style = canvas.grid_style;
    appearance
        .crosshair_color
        .clone_from(&canvas.crosshair_color);
    appearance.crosshair_width = canvas.crosshair_width;
    appearance.crosshair_style = canvas.crosshair_style;
    appearance
}

impl ChartType {
    const fn shows_ohlc_legend(self) -> bool {
        matches!(
            self,
            Self::Candles
                | Self::HollowCandles
                | Self::HollowCandlesBullish
                | Self::HollowCandlesBearish
                | Self::HeikinAshi
                | Self::Footprint
                | Self::Bars
        )
    }

    /// Whether Aeris Charts draws the price series through its Heikin Ashi projection.
    pub(crate) const fn heikin_ashi(self) -> bool {
        matches!(self, Self::HeikinAshi)
    }

    /// Whether the price series holds the product's OHLC bars (as candles, bars or a TPO), which
    /// session volume profiles read. A footprint leaves the price series as whitespace.
    pub(crate) const fn draws_ohlc_bars(self) -> bool {
        matches!(
            self,
            Self::Candles
                | Self::HollowCandles
                | Self::HollowCandlesBullish
                | Self::HollowCandlesBearish
                | Self::HeikinAshi
                | Self::Tpo
                | Self::Bars
        )
    }

    /// The engine candle-body presentation of this chart type; `Solid` for every non-hollow
    /// type. Hollow bodies are engine-owned (`CandleBody`); the host supplies only colors.
    pub(crate) const fn candle_body(self) -> aeris_charts_engine::CandleBody {
        match self {
            Self::HollowCandles => aeris_charts_engine::CandleBody::Hollow,
            Self::HollowCandlesBullish => aeris_charts_engine::CandleBody::HollowBullish,
            Self::HollowCandlesBearish => aeris_charts_engine::CandleBody::HollowBearish,
            _ => aeris_charts_engine::CandleBody::Solid,
        }
    }

    /// Built-in OHLC chart types Aeris Charts can render from the product price series.
    pub const ALL: [Self; 13] = [
        Self::Candles,
        Self::HollowCandles,
        Self::HollowCandlesBullish,
        Self::HollowCandlesBearish,
        Self::HeikinAshi,
        Self::Footprint,
        Self::Tpo,
        Self::Bars,
        Self::Line,
        Self::LineWithMarkers,
        Self::Area,
        Self::Baseline,
        Self::BrushableArea,
    ];

    /// Returns the header and menu label.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Candles => tr!(chart_ui::CHART_TYPE_CANDLES),
            Self::HollowCandles => tr!(chart_ui::CHART_TYPE_HOLLOW_CANDLES),
            Self::HollowCandlesBullish => tr!(chart_ui::CHART_TYPE_HOLLOW_CANDLES_BULLISH),
            Self::HollowCandlesBearish => tr!(chart_ui::CHART_TYPE_HOLLOW_CANDLES_BEARISH),
            Self::HeikinAshi => tr!(chart_ui::CHART_TYPE_HEIKIN_ASHI),
            Self::Footprint => tr!(chart_ui::CHART_TYPE_FOOTPRINT),
            Self::Tpo => tr!(chart_ui::CHART_TYPE_TPO),
            Self::Bars => tr!(chart_ui::CHART_TYPE_BARS),
            Self::Line => tr!(chart_ui::CHART_TYPE_LINE),
            Self::LineWithMarkers => tr!(chart_ui::CHART_TYPE_LINE_WITH_MARKERS),
            Self::Area => tr!(chart_ui::CHART_TYPE_AREA),
            Self::Baseline => tr!(chart_ui::CHART_TYPE_BASELINE),
            Self::BrushableArea => tr!(chart_ui::CHART_TYPE_BRUSHABLE_AREA),
        }
    }

    /// Returns the durable preference identifier.
    #[must_use]
    pub const fn identifier(self) -> &'static str {
        match self {
            Self::Candles => "candles",
            Self::HollowCandles => "hollow_candles",
            Self::HollowCandlesBullish => "hollow_candles_bullish",
            Self::HollowCandlesBearish => "hollow_candles_bearish",
            Self::HeikinAshi => "heikin_ashi",
            Self::Footprint => "footprint",
            Self::Tpo => "tpo",
            Self::Bars => "bars",
            Self::Line => "line",
            Self::LineWithMarkers => "line_with_markers",
            Self::Area => "area",
            Self::Baseline => "baseline",
            Self::BrushableArea => "brushable_area",
        }
    }

    /// Parses a stored identifier, ignoring unknown values.
    #[must_use]
    pub fn from_identifier(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|chart_type| chart_type.identifier() == value.trim())
    }

    /// Values the product price series holds for one OHLC bar. A footprint keeps only the bar
    /// grid on the price series (whitespace), so no candle exists behind or beside it and bars
    /// the trade tape does not cover stay empty.
    pub(crate) const fn primary_values(self, ohlc: [f64; 4]) -> [f64; 4] {
        match self {
            Self::Footprint => [f64::NAN; 4],
            _ => ohlc,
        }
    }

    pub(crate) const fn series_kind(self) -> aeris_charts_engine::SeriesKind {
        match self {
            Self::Candles
            | Self::HollowCandles
            | Self::HollowCandlesBullish
            | Self::HollowCandlesBearish
            | Self::HeikinAshi
            | Self::Footprint => aeris_charts_engine::SeriesKind::Candlestick,
            Self::Tpo => aeris_charts_engine::SeriesKind::Tpo,
            Self::Bars => aeris_charts_engine::SeriesKind::Bar,
            Self::Line | Self::LineWithMarkers => aeris_charts_engine::SeriesKind::Line,
            Self::Area | Self::BrushableArea => aeris_charts_engine::SeriesKind::Area,
            Self::Baseline => aeris_charts_engine::SeriesKind::Baseline,
        }
    }
}

/// Aggregate state used by drawing-toolbar lock controls.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DrawingsLockSummary {
    pub total: usize,
    pub locked_count: usize,
    pub all_locked: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum SeriesMutation {
    #[default]
    None,
    Snapshot,
    Append,
    TailReplace,
}

/// The volume indicator on a chart: the outputs of the Aeris Charts binding drawing it and the
/// settings it was built from. The columns output is also the binding identity.
#[derive(Clone, Debug)]
struct VolumeIndicator {
    columns: u32,
    average: u32,
    settings: VolumeSettings,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum PointerInteractionState {
    #[default]
    Active,
    Suspended,
}

impl SeriesMutation {
    #[cfg(feature = "diagnostics")]
    const fn label(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Snapshot => "snapshot",
            Self::Append => "append",
            Self::TailReplace => "tail_replace",
        }
    }
}

/// A GPUI entity hosting one authoritative Aeris Charts chart engine and renderer.
pub struct AerisChartView {
    engine: ChartEngine,
    /// The platform theme the chart paints in; its mode selects the Aeris Charts theme.
    platform: AerisTheme,
    /// Chart colors of the platform preset, pinned over Aeris Charts' own theme.
    palette: PresetPalette,
    renderer: GpuiChartRenderer,
    data_bridge: Option<ChartDataBridge>,
    displayed_provenance: DisplayedProvenance,
    price_divisor: f64,
    quantity_divisor: f64,
    /// Product volume weights and OHLC bars, always allocated and never drawn: the volume
    /// indicator, volume profile and data-bound drawings read them.
    product_series: ProductSeries,
    volume: Option<VolumeIndicator>,
    /// Settings of removed volume indicators the undo history can bring back, by the binding
    /// each had.
    retired_volumes: std::collections::VecDeque<(u32, VolumeSettings)>,
    /// Engine handle of the visible-range volume profile drawn on the price series.
    volume_profile: Option<aeris_charts_engine::NativePrimitiveId>,
    session_profiles: session_profiles::SessionProfiles,
    asset_legend_title: String,
    provider_display_name: Option<String>,
    /// Instrument symbol of the loaded series, naming exported chart images.
    asset_symbol: String,
    /// A load the trader is waiting on, shown by the symbol legend itself so the
    /// notice sits where they are already reading the symbol.
    asset_loading: LegendPresence,
    legend_panes: Vec<LegendPaneLayout>,
    frame: ChartFrame,
    axis_prims: Vec<Prim>,
    built_for: (f32, f32, f32),
    layout_dirty: bool,
    fitted: bool,
    /// Host-selected presentation per external study, kept for outputs installed later.
    study_styles: std::collections::BTreeMap<u64, studies::StudyStyle>,
    study_update_badges: std::collections::BTreeMap<u64, studies::ChartStudyUpdateBadge>,
    /// The color Aeris Charts gave each external study output when it was installed.
    study_default_colors: std::collections::BTreeMap<(u64, usize), Option<String>>,
    /// Separate-pane heights the user chose, restored onto panes as they appear.
    pane_heights: pane_heights::PaneHeights,
    /// Window bounds of the chart canvas from the latest prepaint.
    viewport_bounds: Bounds<Pixels>,
    /// GPUI event translation; every interaction decision lives in the Aeris Charts controller.
    input: GpuiChartInput,
    /// The single scheduled wake for deferred engine input work (trading-tooltip dwell).
    input_wake: Option<Task<()>>,
    focus_handle: Option<FocusHandle>,
    pointer_interaction: PointerInteractionState,
    instrument_price_precision: u8,
    instrument_price_increment: Option<i64>,
    instrument_price_scale: u8,
    price_precision_override: Option<u8>,
    chart_type: ChartType,
    /// The user's own appearance while Aeris Charts paints a derived one: the platform palette
    /// pins theme-following colors. This keeps what the user chose, with its theme
    /// provenance, so readback, persistence and a preset switch never see the derivation.
    /// `None` only until the next paint reads the engine's appearance after construction or
    /// a reset.
    appearance_intent: Option<ChartAppearanceSettings>,
    /// Host-owned axis colors, painted after every engine theme or canvas change.
    axis_appearance: ChartAxisAppearance,
    order_flow_settings: OrderFlowSettings,
    order_flow_state: Option<OrderFlowChartState>,
    order_book_depth_state: Option<OrderBookDepthState>,
    depth_heatmap_state: Option<DepthHeatmapState>,
    open_interest_state: OpenInterestChartState,
    liquidations_state: LiquidationsChartState,
    product_bars: ProductPriceBars,
    legend_options: ChartLegendOptions,
    /// Legend row pinned open by clicking it, so its controls stay steadily visible and clickable
    /// without flickering when crosshair values change.
    active_legend_item: Option<LegendItem>,
    /// Host content placed under the symbol legend row, such as the trading host's order
    /// buttons. The chart only positions it; the host owns its state and behavior.
    legend_accessory: Option<AnyView>,
    /// Host content placed ahead of the symbol legend title, such as the instrument's
    /// exchange logo, shown while the legend's symbol logo is on.
    legend_symbol_mark: Option<AnyView>,
    /// Transient host-projected plan levels. These are deliberately separate
    /// from Aeris Charts-owned user drawings and are reinstalled with price series.
    session_plan_levels: Vec<(f64, String)>,
    session_plan_price_line_ids: Vec<u32>,
    /// Monotonic revision of stable user-authored chart presentation state.
    /// Market-data updates, hover, cursor and transient gestures never touch it.
    user_state_revision: u64,
    /// The pending one-second self-wake. Held so only one is ever in flight.
    clock_tick: Option<Task<()>>,
    /// Monotonic presentation-clock revision. It advances once per scheduled clock wake and is
    /// intentionally separate from durable user state so a ticking header never dirties storage.
    clock_revision: u64,
    #[cfg(feature = "diagnostics")]
    last_snapshot_installation_nanos: Option<u64>,
    #[cfg(feature = "diagnostics")]
    live_evidence_enabled: bool,
    #[cfg(feature = "diagnostics")]
    live_evidence_rebuilds: u16,
    #[cfg(feature = "diagnostics")]
    live_evidence_mouse_downs: u8,
}

impl AerisChartView {
    /// Drains bounded, user-originated crosshair/time-range events for a host link coordinator.
    pub fn take_sync_events(&mut self) -> Vec<aeris_charts_engine::ChartSyncEvent> {
        self.engine.take_sync_events()
    }

    /// Applies a coordinator-originated event without echoing it back to the coordinator.
    pub fn apply_external_sync_event(
        &mut self,
        kind: &aeris_charts_engine::ChartSyncEventKind,
    ) -> bool {
        let changed = self.engine.apply_external_sync_event(kind);
        if changed {
            self.layout_dirty = true;
        }
        changed
    }

    /// Creates an empty Aeris Charts-owned surface without inventing market data.
    #[must_use]
    pub fn empty() -> Self {
        Self::empty_with_theme(AerisTheme::dark())
    }

    /// Creates an empty chart using Aeris Charts' canonical theme tokens.
    ///
    /// # Panics
    ///
    /// Panics when the platform font options derived from `platform.css` stop
    /// parsing.
    #[must_use]
    pub fn empty_with_theme(theme: AerisTheme) -> Self {
        let mut engine = ChartEngine::new(1024.0, 640.0, 1.0);
        engine.set_theme(chart_theme(theme.mode));
        register_drawing_stamps(&mut engine, &theme);
        apply_platform_chrome_contract(&mut engine, TimeAxisLabels::INTRADAY);
        apply_platform_interaction(&mut engine);
        let product_series = install_product_series(&mut engine);
        sync_chart_language(&mut engine, product_series.volume);
        let mut chart = Self {
            engine,
            platform: theme,
            palette: PresetPalette::for_platform(&theme),
            renderer: GpuiChartRenderer::new(),
            data_bridge: None,
            displayed_provenance: DisplayedProvenance::empty(),
            price_divisor: 1.0,
            quantity_divisor: 1.0,
            product_series,
            volume: None,
            retired_volumes: std::collections::VecDeque::new(),
            asset_legend_title: String::new(),
            provider_display_name: None,
            asset_symbol: String::new(),
            asset_loading: LegendPresence::Absent,
            legend_panes: Vec::new(),
            frame: ChartFrame::default(),
            axis_prims: Vec::new(),
            built_for: (0.0, 0.0, 0.0),
            layout_dirty: true,
            fitted: false,
            study_styles: std::collections::BTreeMap::new(),
            study_update_badges: std::collections::BTreeMap::new(),
            study_default_colors: std::collections::BTreeMap::new(),
            pane_heights: pane_heights::PaneHeights::default(),
            volume_profile: None,
            session_profiles: session_profiles::SessionProfiles::default(),
            viewport_bounds: Bounds::default(),
            input: GpuiChartInput::default(),
            input_wake: None,
            focus_handle: None,
            pointer_interaction: PointerInteractionState::Active,
            instrument_price_precision: 2,
            instrument_price_increment: None,
            instrument_price_scale: 2,
            price_precision_override: None,
            chart_type: ChartType::Candles,
            appearance_intent: None,
            axis_appearance: ChartAxisAppearance::default(),
            order_flow_settings: OrderFlowSettings::default(),
            order_flow_state: None,
            order_book_depth_state: None,
            depth_heatmap_state: None,
            open_interest_state: OpenInterestChartState::default(),
            liquidations_state: LiquidationsChartState::default(),
            product_bars: ProductPriceBars::default(),
            legend_options: ChartLegendOptions::default(),
            active_legend_item: None,
            legend_accessory: None,
            legend_symbol_mark: None,
            session_plan_levels: Vec::new(),
            session_plan_price_line_ids: Vec::new(),
            user_state_revision: 0,
            clock_tick: None,
            clock_revision: 0,
            #[cfg(feature = "diagnostics")]
            last_snapshot_installation_nanos: None,
            #[cfg(feature = "diagnostics")]
            live_evidence_enabled: std::env::var_os("AERIS_LIVE_EVIDENCE").is_some(),
            #[cfg(feature = "diagnostics")]
            live_evidence_rebuilds: 0,
            #[cfg(feature = "diagnostics")]
            live_evidence_mouse_downs: 0,
        };
        chart.sync_painted_appearance();
        chart
    }

    /// Creates a chart from the bounded embedded replay using Aeris Charts' own styling.
    ///
    /// # Panics
    ///
    /// Panics only if the application-owned embedded fixture violates its own
    /// validation contract.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn new() -> Self {
        let replay = EmbeddedReplaySource
            .load_snapshot(LoadEmbeddedReplay { bar_count: 600 })
            .expect("the embedded replay is validated application data");
        Self::with_replay(&replay)
    }

    /// Creates a chart from one validated application replay snapshot.
    ///
    /// A snapshot that cannot establish resumable sequence state installs
    /// without a live bridge instead of panicking the UI thread.
    #[must_use]
    pub fn with_replay(replay: &ReplaySnapshot) -> Self {
        Self::with_replay_and_theme(replay, AerisTheme::dark())
    }

    /// Creates a replay-backed chart using Aeris Charts' canonical theme tokens.
    ///
    /// # Panics
    ///
    /// Panics when the platform font options derived from `platform.css` stop
    /// parsing.
    #[must_use]
    pub fn with_replay_and_theme(replay: &ReplaySnapshot, theme: AerisTheme) -> Self {
        let mut engine = ChartEngine::new(1024.0, 640.0, 1.0);
        engine.set_theme(chart_theme(theme.mode));
        register_drawing_stamps(&mut engine, &theme);
        apply_replay_contract(&mut engine, replay);
        apply_platform_interaction(&mut engine);
        apply_replay_time_scale_defaults(&mut engine, replay);
        let product_series = install_product_series(&mut engine);
        sync_chart_language(&mut engine, product_series.volume);
        let mut product_bars = ProductPriceBars::default();
        install_replay(
            &mut engine,
            product_series,
            replay,
            ChartType::Candles,
            &mut product_bars,
        );
        let data_bridge = ChartDataBridge::try_new(chart_data_queue_capacity(), replay).ok();
        debug_assert!(data_bridge.is_some());
        let mut chart = Self {
            engine,
            platform: theme,
            palette: PresetPalette::for_platform(&theme),
            renderer: GpuiChartRenderer::new(),
            data_bridge,
            displayed_provenance: DisplayedProvenance::from_snapshot(replay),
            price_divisor: replay_price_divisor(replay),
            quantity_divisor: replay_quantity_divisor(replay),
            product_series,
            volume: None,
            retired_volumes: std::collections::VecDeque::new(),
            asset_legend_title: replay_legend_title(replay, None),
            provider_display_name: None,
            asset_symbol: replay.instrument().symbol.clone(),
            asset_loading: LegendPresence::Absent,
            legend_panes: Vec::new(),
            frame: ChartFrame::default(),
            axis_prims: Vec::new(),
            built_for: (0.0, 0.0, 0.0),
            layout_dirty: true,
            fitted: false,
            study_styles: std::collections::BTreeMap::new(),
            study_update_badges: std::collections::BTreeMap::new(),
            study_default_colors: std::collections::BTreeMap::new(),
            pane_heights: pane_heights::PaneHeights::default(),
            volume_profile: None,
            session_profiles: session_profiles::SessionProfiles::default(),
            viewport_bounds: Bounds::default(),
            input: GpuiChartInput::default(),
            input_wake: None,
            focus_handle: None,
            pointer_interaction: PointerInteractionState::Active,
            instrument_price_precision: replay_display_precision(replay),
            instrument_price_increment: replay.instrument().price_increment,
            instrument_price_scale: replay.instrument().precision.price_scale(),
            price_precision_override: None,
            chart_type: ChartType::Candles,
            appearance_intent: None,
            axis_appearance: ChartAxisAppearance::default(),
            order_flow_settings: OrderFlowSettings::default(),
            order_flow_state: None,
            order_book_depth_state: None,
            depth_heatmap_state: None,
            open_interest_state: OpenInterestChartState::default(),
            liquidations_state: LiquidationsChartState::default(),
            product_bars,
            legend_options: ChartLegendOptions::default(),
            active_legend_item: None,
            legend_accessory: None,
            legend_symbol_mark: None,
            session_plan_levels: Vec::new(),
            session_plan_price_line_ids: Vec::new(),
            user_state_revision: 0,
            clock_tick: None,
            clock_revision: 0,
            #[cfg(feature = "diagnostics")]
            last_snapshot_installation_nanos: None,
            #[cfg(feature = "diagnostics")]
            live_evidence_enabled: std::env::var_os("AERIS_LIVE_EVIDENCE").is_some(),
            #[cfg(feature = "diagnostics")]
            live_evidence_rebuilds: 0,
            #[cfg(feature = "diagnostics")]
            live_evidence_mouse_downs: 0,
        };
        chart.sync_painted_appearance();
        chart.apply_selected_price_format();
        chart
    }

    /// Uses the selected provider's published name rather than deriving it from a venue code.
    pub fn set_provider_display_name(&mut self, name: &str, replay: &ReplaySnapshot) {
        self.provider_display_name = Some(name.to_string());
        self.asset_legend_title = replay_legend_title(replay, Some(name));
    }

    #[must_use]
    pub fn legend_title(&self) -> &str {
        &self.asset_legend_title
    }

    /// Replaces Aeris Charts' authoritative series data with one validated snapshot.
    ///
    /// # Errors
    ///
    /// Returns an error if the snapshot cannot establish resumable sequence state.
    pub fn load_replay(&mut self, replay: &ReplaySnapshot) -> Result<(), ReplayValidationError> {
        #[cfg(feature = "diagnostics")]
        let snapshot_install_started = Instant::now();
        if let Some(bridge) = &mut self.data_bridge {
            bridge.install_snapshot(replay)?;
        } else {
            self.data_bridge = Some(ChartDataBridge::try_new(
                chart_data_queue_capacity(),
                replay,
            )?);
        }
        install_replay(
            &mut self.engine,
            self.product_series,
            replay,
            self.chart_type,
            &mut self.product_bars,
        );
        apply_replay_contract(&mut self.engine, replay);
        apply_replay_time_scale_defaults(&mut self.engine, replay);
        self.apply_price_series_kind();
        self.displayed_provenance.replace_snapshot(replay);
        self.asset_legend_title =
            replay_legend_title(replay, self.provider_display_name.as_deref());
        self.asset_symbol.clone_from(&replay.instrument().symbol);
        self.price_divisor = replay_price_divisor(replay);
        self.quantity_divisor = replay_quantity_divisor(replay);
        self.instrument_price_precision = replay_display_precision(replay);
        self.instrument_price_increment = replay.instrument().price_increment;
        self.instrument_price_scale = replay.instrument().precision.price_scale();
        self.apply_selected_price_format();
        self.invalidate_series_layout();
        self.fitted = false;
        #[cfg(feature = "diagnostics")]
        {
            self.last_snapshot_installation_nanos = Some(
                u64::try_from(snapshot_install_started.elapsed().as_nanos()).unwrap_or(u64::MAX),
            );
        }
        Ok(())
    }

    /// Restores Aeris Charts' native default time scale and automatic price scales.
    pub fn reset_view(&mut self) {
        self.engine.reset_view();
        self.invalidate_series_layout();
        self.fitted = true;
    }

    /// Places host content under the symbol legend row of the main pane, or removes it.
    /// Presses on it stay with the host and never reach chart input.
    pub fn set_legend_accessory(&mut self, accessory: Option<AnyView>) {
        self.legend_accessory = accessory;
    }

    /// Places host content ahead of the symbol legend title, or removes it. It shows only
    /// while [`ChartLegendOptions::symbol_logo`] is on.
    pub fn set_legend_symbol_mark(&mut self, mark: Option<AnyView>) {
        self.legend_symbol_mark = mark;
    }

    /// Selects a Aeris Charts-owned theme without changing chart data or viewport.
    ///
    /// # Panics
    ///
    /// Panics when the platform font options derived from `platform.css` stop
    /// parsing.
    pub fn set_theme(&mut self, theme: AerisTheme) {
        let time_labels = TimeAxisLabels::of(&self.engine);
        let prev_canvas = self.canvas_overlay_theme();
        self.platform = theme;
        self.palette = PresetPalette::for_platform(&theme);
        let next_canvas = self.canvas_overlay_theme();
        if (prev_canvas.preset, prev_canvas.mode) != (next_canvas.preset, next_canvas.mode) {
            // Re-registering issues fresh raster keys, so it happens only on a real change.
            register_drawing_stamps(&mut self.engine, &next_canvas);
        }
        self.engine.set_theme(chart_theme(next_canvas.mode));
        // Preset colors are pinned to the theme, so they follow a switch.
        self.sync_painted_appearance();
        apply_platform_chrome_contract(&mut self.engine, time_labels);
        self.sync_big_trades_options();
        self.redraw_session_profiles();
        self.invalidate_series_layout();
    }

    /// Returns the time scale to the newest bar without changing its zoom.
    pub fn scroll_to_latest(&mut self) {
        self.engine.scroll_to_latest();
        self.invalidate_series_layout();
    }

    /// Returns the settled visible time range in Unix nanoseconds.
    #[must_use]
    pub fn visible_time_range_unix_nanos(&self) -> Option<(i64, i64)> {
        let (clamped_start, clamped_end) = self.engine.visible_time_range()?;
        let (logical_start, logical_end) = self.engine.visible_logical_range()?;
        let (times, _) = self.engine.data_layer().series_data(0)?;
        let first = times.first()?.to_f64()?;
        let last = times.last()?.to_f64()?;
        let first_index = self.engine.time_to_index(first, false)?.to_f64()?;
        let last_index = self.engine.time_to_index(last, false)?.to_f64()?;
        let logical_span = last_index - first_index;
        let time_span = last - first;
        let seconds_per_logical =
            (logical_span > 0.0 && time_span > 0.0).then_some(time_span / logical_span);
        let start = seconds_per_logical
            .filter(|_| logical_start < first_index)
            .map_or(clamped_start, |step| {
                first + (logical_start - first_index) * step
            });
        let end = seconds_per_logical
            .filter(|_| logical_end > last_index)
            .map_or(clamped_end, |step| last + (logical_end - last_index) * step);
        let start = (start * 1_000_000_000.0).round().to_i64()?;
        let end = (end * 1_000_000_000.0).round().to_i64()?;
        (start < end).then_some((start, end))
    }

    /// Returns active main-pane pixel geometry and Y-scale parameters for viewport-aware studies.
    #[must_use]
    pub fn viewport_geometry(&self) -> Option<ChartViewportGeometry> {
        let pane_w = self.engine.pane_w;
        let pane_h = self.engine.pane_h;
        if !pane_w.is_finite() || !pane_h.is_finite() || pane_w <= 0.0 || pane_h <= 0.0 {
            return None;
        }
        let series_id = self
            .primary_series_id_on_scale(0, PriceScaleTarget::Right)
            .unwrap_or(0);
        let bottom_coord = if pane_h > 1.0 { pane_h - 1.0 } else { pane_h };
        let fallback_range = self
            .engine
            .price_scale_visible_range_for(0, PriceScaleTarget::Right);
        let price_min = self
            .engine
            .series_coordinate_to_price(series_id, bottom_coord)
            .or_else(|| fallback_range.map(|(lo, _)| lo))
            .filter(|p| p.is_finite())?;
        let price_max = self
            .engine
            .series_coordinate_to_price(series_id, 0.0)
            .or_else(|| fallback_range.map(|(_, hi)| hi))
            .filter(|p| p.is_finite())?;
        let is_log_scale = self.engine.price_scale_mode_for(0, PriceScaleTarget::Right)
            == Some(aeris_charts_engine::PriceScaleMode::Logarithmic);
        let dpr = if self.engine.dpr.is_finite() && self.engine.dpr > 0.0 {
            self.engine.dpr
        } else {
            1.0
        };
        let bar_spacing_px = self.engine.bar_spacing();
        let x_bar0_px = if self.engine.time_scale.points_len() > 0 {
            let coord = self.engine.time_scale.index_to_coordinate(0);
            if coord.is_finite() { coord } else { 0.0 }
        } else {
            0.0
        };
        Some(ChartViewportGeometry {
            pane_width_px: pane_w,
            pane_height_px: pane_h,
            dpr,
            price_min,
            price_max,
            is_log_scale,
            bar_spacing_px: if bar_spacing_px.is_finite() && bar_spacing_px >= 0.0 {
                bar_spacing_px
            } else {
                0.0
            },
            x_bar0_px,
        })
    }

    /// Returns the active chart theme palette mapped for theme-aware studies.
    #[must_use]
    pub fn theme_palette(&self) -> ChartThemePalette {
        let overlay = self.canvas_overlay_theme();
        let c = overlay.colors;
        let bg_color = match self
            .appearance_intent
            .as_ref()
            .map_or(&aeris_charts_engine::AppearanceColor::Theme, |intent| {
                &intent.background_color
            }) {
            aeris_charts_engine::AppearanceColor::Custom(css_color) => Color::parse_css(css_color)
                .map_or(c.surface, |parsed| {
                    ThemeColor::from_rgba8(parsed.r(), parsed.g(), parsed.b(), parsed.a())
                        .over(c.surface)
                }),
            aeris_charts_engine::AppearanceColor::Theme => c.surface,
        };
        ChartThemePalette {
            is_dark: overlay.mode == aeris_design_system::ThemeMode::Dark,
            bg_rgba: theme_color_rgba_u32(bg_color),
            surface_rgba: theme_color_rgba_u32(c.surface_secondary.over(bg_color)),
            fg_rgba: theme_color_rgba_u32(c.text_default),
            muted_fg_rgba: theme_color_rgba_u32(c.text_secondary.over(bg_color)),
            grid_rgba: theme_color_rgba_u32(c.border.over(bg_color)),
            bull_rgba: theme_color_rgba_u32(c.bullish),
            bear_rgba: theme_color_rgba_u32(c.bearish),
            accent_rgba: theme_color_rgba_u32(c.primary),
        }
    }

    /// Restores a persisted visible time range without replacing chart data.
    pub fn set_visible_time_range_unix_nanos(&mut self, start: i64, end: i64) -> bool {
        if start >= end {
            return false;
        }
        let start_seconds = start.to_f64().unwrap_or(0.0) / 1_000_000_000.0;
        let end_seconds = end.to_f64().unwrap_or(0.0) / 1_000_000_000.0;
        if self.engine.has_future_time_projection()
            && let (Some(logical_start), Some(logical_end)) = (
                self.product_bars.logical_at_time(start_seconds),
                self.product_bars.logical_at_time(end_seconds),
            )
            && logical_start < logical_end
        {
            self.engine
                .set_visible_logical_range(logical_start, logical_end);
            self.invalidate_series_layout();
            self.fitted = true;
            return true;
        }
        self.engine
            .set_visible_time_range(start_seconds, end_seconds);
        self.invalidate_series_layout();
        self.fitted = true;
        true
    }

    /// Whether the chart holds keyboard focus, so keys it leaves unconsumed may act on it.
    #[must_use]
    pub fn has_keyboard_focus(&self, window: &Window) -> bool {
        self.focus_handle
            .as_ref()
            .is_some_and(|handle| handle.is_focused(window))
    }

    /// Gives the chart keyboard focus, as a click on it would.
    pub fn focus_keyboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let handle = self.focus_handle.get_or_insert_with(|| cx.focus_handle());
        window.focus(handle, cx);
    }

    /// Returns whether the newest bar is at the platform's real-time presentation edge, including
    /// its intentional right-side future-time margin.
    #[must_use]
    pub fn is_at_latest(&self) -> bool {
        self.engine.is_at_latest()
    }

    /// Returns whether a provider snapshot has populated the chart surface.
    #[must_use]
    pub const fn has_market_data(&self) -> bool {
        self.data_bridge.is_some()
    }

    /// Width of the right price axis as last laid out, so host overlays can stay clear of it.
    #[must_use]
    pub fn price_axis_width(&self) -> f32 {
        self.engine.axis_w.to_f32().unwrap_or_default()
    }

    /// Width of the plot area left of the price axis as last laid out, so host overlays can
    /// fit inside it.
    #[must_use]
    pub fn plot_width(&self) -> f32 {
        self.engine.pane_w.to_f32().unwrap_or_default()
    }

    /// Marks a load the trader is waiting on, so the symbol legend can carry it.
    ///
    /// Returns whether the surface changed, so a caller polling the host's
    /// lifecycle only repaints on a transition.
    pub const fn set_asset_loading(&mut self, loading: bool) -> bool {
        let changed = self.asset_loading.is_present() != loading;
        self.asset_loading = if loading {
            LegendPresence::Present
        } else {
            LegendPresence::Absent
        };
        changed
    }

    /// Enqueues one replay update for the next chart frame.
    ///
    /// Only a drawn frame drains the bridge, so a chart that is not on screen (a pane
    /// behind a maximized one, or behind another page) fills it. A full bridge
    /// is applied to the engine here before the update joins it, which keeps an undrawn
    /// chart current instead of discarding its updates for a full resnapshot.
    ///
    /// # Errors
    ///
    /// Returns the unchanged update when no market series is installed.
    pub fn try_queue_replay_update(
        &mut self,
        update: ReplayStreamUpdate,
    ) -> Result<(), Box<ReplayStreamUpdate>> {
        if self
            .data_bridge
            .as_ref()
            .is_some_and(ChartDataBridge::is_full)
        {
            let _ = self.apply_pending_data();
        }
        let Some(bridge) = &mut self.data_bridge else {
            return Err(Box::new(update));
        };
        bridge.try_push(update)
    }

    /// Returns the number of replay commands waiting for the next frame.
    #[must_use]
    pub fn queued_replay_update_count(&self) -> usize {
        self.data_bridge
            .as_ref()
            .map_or(0, ChartDataBridge::queued_update_count)
    }

    /// Returns the next sequence expected by the chart bridge.
    #[must_use]
    pub fn expected_replay_sequence(&self) -> Option<u64> {
        self.data_bridge
            .as_ref()
            .and_then(ChartDataBridge::expected_sequence)
    }

    /// Returns bounded queue and resnapshot telemetry for this chart subscription.
    #[must_use]
    pub fn replay_bridge_metrics(&self) -> ChartBridgeMetrics {
        self.data_bridge
            .as_ref()
            .map_or_else(ChartBridgeMetrics::default, ChartDataBridge::metrics)
    }

    /// Takes the most recent foreground duration for installing one queued snapshot.
    #[cfg(feature = "diagnostics")]
    pub fn take_snapshot_installation_nanos(&mut self) -> Option<u64> {
        self.last_snapshot_installation_nanos.take()
    }

    /// Returns the CSS viewport dimensions observed by the most recent native canvas prepaint.
    #[cfg(feature = "diagnostics")]
    #[must_use]
    pub const fn rendered_viewport_size(&self) -> (f32, f32) {
        (self.built_for.0, self.built_for.1)
    }

    /// Finds a painted protective order's drag hit using the engine's price scale and hit test.
    /// Diagnostics only: the host never computes chart interaction geometry.
    #[cfg(feature = "diagnostics")]
    pub fn diagnostic_trading_order_hit_point(
        &self,
        order_id: &str,
        price: f64,
    ) -> Option<gpui::Point<Pixels>> {
        let y = self.engine.series_price_to_coordinate(0, price)?;
        let x = (32..(self.engine.pane_w.to_i32()? - 32))
            .step_by(8)
            .map(f64::from)
            .find(|&x| {
                self.engine.trading_hit_at(x, y).is_some_and(|hit| {
                    hit.kind == aeris_charts_engine::TradingHitKind::OrderLine
                        && matches!(hit.object, aeris_charts_engine::TradingObjectId::Order(id) if id.as_str() == order_id)
                })
            })?;
        Some(gpui::point(
            self.viewport_bounds.origin.x + px((x + self.engine.pane_left).to_f32()?),
            self.viewport_bounds.origin.y + px(y.to_f32()?),
        ))
    }

    /// Offers recovery to a bounded worker queue and marks dispatch only after acceptance.
    ///
    /// # Errors
    ///
    /// Returns the worker queue's rejection without changing bridge dispatch state.
    pub fn try_dispatch_replay_recovery<DispatchError>(
        &mut self,
        dispatch: impl FnOnce(ReplayRecoveryCommand) -> Result<(), DispatchError>,
    ) -> Result<bool, DispatchError> {
        let Some(bridge) = &mut self.data_bridge else {
            return Ok(false);
        };
        bridge.try_dispatch_recovery(dispatch)
    }

    /// Installs a response only when its request ID matches the active dispatched recovery.
    ///
    /// # Errors
    ///
    /// Returns an error if the correlated snapshot cannot establish resumable chart state.
    pub fn install_replay_recovery(
        &mut self,
        request_id: u64,
        replay: &ReplaySnapshot,
    ) -> Result<bool, ReplayValidationError> {
        let Some(bridge) = &mut self.data_bridge else {
            return Ok(false);
        };
        if !bridge.install_recovery_snapshot(request_id, replay)? {
            return Ok(false);
        }
        install_replay(
            &mut self.engine,
            self.product_series,
            replay,
            self.chart_type,
            &mut self.product_bars,
        );
        apply_replay_contract(&mut self.engine, replay);
        self.apply_price_series_kind();
        self.displayed_provenance.replace_snapshot(replay);
        self.asset_legend_title =
            replay_legend_title(replay, self.provider_display_name.as_deref());
        self.asset_symbol.clone_from(&replay.instrument().symbol);
        self.price_divisor = replay_price_divisor(replay);
        self.quantity_divisor = replay_quantity_divisor(replay);
        self.instrument_price_precision = replay_display_precision(replay);
        self.instrument_price_increment = replay.instrument().price_increment;
        self.instrument_price_scale = replay.instrument().precision.price_scale();
        self.apply_selected_price_format();
        self.invalidate_series_layout();
        Ok(true)
    }

    /// Records failure only for the active correlated recovery request.
    pub fn mark_replay_recovery_failed(&mut self, request_id: u64) -> bool {
        self.data_bridge
            .as_mut()
            .is_some_and(|bridge| bridge.mark_recovery_failed(request_id))
    }

    /// Blocks ordered chart updates and requests a correlated replacement snapshot.
    pub fn mark_replay_stream_invalid(&mut self) {
        if let Some(bridge) = &mut self.data_bridge {
            bridge.mark_stream_invalid();
        }
    }

    /// Returns canonical evidence for the latest value installed into Aeris Charts.
    #[must_use]
    pub fn latest_market_provenance(&self) -> Option<&MarketEventProvenance> {
        self.displayed_provenance.latest()
    }

    /// Applies every replay command the bridge is holding.
    ///
    /// The frame does this before painting. A host that drives the chart without
    /// a frame, such as a headless test, calls it to read the queued updates back.
    pub fn apply_queued_replay_updates(&mut self) {
        let _ = self.apply_pending_data();
    }

    fn apply_pending_data(&mut self) -> SeriesMutation {
        let Some(bridge) = &mut self.data_bridge else {
            return SeriesMutation::None;
        };
        match bridge.drain_merged() {
            Ok(Some(update)) if update.mutates_series() => {
                #[cfg(feature = "diagnostics")]
                let snapshot_install_started = update.snapshot().map(|_| Instant::now());
                let previous_timestamp = self
                    .displayed_provenance
                    .latest()
                    .map(|provenance| provenance.exchange_timestamp_unix_nanos);
                let mutation = if update.snapshot().is_some() {
                    SeriesMutation::Snapshot
                } else if update.accepted_deltas().iter().any(|item| {
                    previous_timestamp.is_none_or(|previous| {
                        item.provenance().exchange_timestamp_unix_nanos > previous
                    })
                }) {
                    SeriesMutation::Append
                } else {
                    SeriesMutation::TailReplace
                };
                if let Some(snapshot) = update.snapshot() {
                    self.displayed_provenance.replace_snapshot(snapshot);
                    self.asset_legend_title =
                        replay_legend_title(snapshot, self.provider_display_name.as_deref());
                    self.asset_symbol.clone_from(&snapshot.instrument().symbol);
                    self.instrument_price_precision = replay_display_precision(snapshot);
                    self.instrument_price_increment = snapshot.instrument().price_increment;
                    self.instrument_price_scale = snapshot.instrument().precision.price_scale();
                }
                let previous_precision = self.instrument_price_precision;
                if self.instrument_price_increment.is_none() {
                    self.instrument_price_precision =
                        self.instrument_price_precision.max(price_display_precision(
                            update.accepted_deltas().iter().flat_map(|item| {
                                let bar = item.value();
                                [bar.open, bar.high, bar.low, bar.close]
                            }),
                            self.instrument_price_scale,
                        ));
                }
                self.displayed_provenance.extend(update.accepted_deltas());
                apply_merged_chart_data(
                    &mut self.engine,
                    self.product_series,
                    &mut self.price_divisor,
                    &mut self.quantity_divisor,
                    self.chart_type,
                    &mut self.product_bars,
                    &update,
                );
                if let Some(snapshot) = update.snapshot() {
                    apply_replay_contract(&mut self.engine, snapshot);
                }
                if mutation == SeriesMutation::Snapshot {
                    self.sync_brushable_interaction();
                    self.apply_price_series_kind();
                } else if mutation == SeriesMutation::Append {
                    self.refresh_session_profiles_after_append();
                }
                if mutation == SeriesMutation::Snapshot
                    || previous_precision != self.instrument_price_precision
                {
                    self.apply_selected_price_format();
                }
                if mutation == SeriesMutation::TailReplace {
                    self.invalidate_series_frame();
                } else {
                    self.invalidate_series_layout();
                }
                #[cfg(feature = "diagnostics")]
                if let Some(started) = snapshot_install_started {
                    self.last_snapshot_installation_nanos =
                        Some(u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX));
                }
                mutation
            }
            Ok(_) => SeriesMutation::None,
            Err(error) => {
                bridge.mark_stream_invalid();
                diagnostic!("replay update rejected; snapshot required: {error}");
                SeriesMutation::None
            }
        }
    }

    fn invalidate_series_frame(&mut self) {
        self.frame = ChartFrame::default();
        self.axis_prims.clear();
    }

    /// Wakes the surface once a second so the countdown to the next bar moves on
    /// the clock instead of on market activity.
    ///
    /// Every other repaint here happens because a message arrived. On a quiet
    /// market the countdown simply held its last value and then jumped by
    /// however many seconds had passed when the next trade landed, which reads
    /// as a frozen feed on a connection that is perfectly healthy. The wake is
    /// aligned to the second boundary being counted down to, and the engine only
    /// rebuilds when that second actually changes.
    fn schedule_clock_tick(&mut self, cx: &mut Context<Self>) {
        if self.clock_tick.is_some() {
            return;
        }
        let delay = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|since_epoch| {
                CHART_CLOCK_INTERVAL
                    .checked_sub(Duration::from_nanos(u64::from(since_epoch.subsec_nanos())))
            })
            .unwrap_or(CHART_CLOCK_INTERVAL);
        self.clock_tick = Some(cx.spawn(async move |chart, cx| {
            cx.background_executor().timer(delay).await;
            let _ = chart.update(cx, |chart, chart_cx| {
                chart.clock_tick = None;
                chart.clock_revision = chart.clock_revision.wrapping_add(1);
                chart_cx.notify();
            });
        }));
    }

    fn pin_host_clock(&mut self) {
        let Ok(now) = SystemTime::now().duration_since(UNIX_EPOCH) else {
            return;
        };
        self.engine.set_now_seconds(now.as_secs_f64());
    }

    fn apply_selected_price_format(&mut self) {
        let precision = self
            .price_precision_override
            .unwrap_or(self.instrument_price_precision)
            .min(18);
        let min_move = price_format_min_move(precision);
        let Some((pane, target)) = self.engine.series_price_scale(0) else {
            return;
        };
        let applied =
            self.engine
                .set_price_format_for_scale(pane, target, u32::from(precision), min_move);
        debug_assert!(applied);
    }

    fn primary_series_id_on_scale(&self, pane: usize, target: PriceScaleTarget) -> Option<u32> {
        self.engine
            .primary_series_on_price_scale(pane, target)
            .map(|series| series.series_id)
    }

    fn product_price_line_visible(&self) -> bool {
        [PriceScaleTarget::Right, PriceScaleTarget::Left]
            .into_iter()
            .filter_map(|target| self.engine.primary_series_on_price_scale(0, target))
            .any(|series| series.series_id == 0 && series.price_line_visible)
    }

    /// Host-owned price-series chart type forwarded to Aeris Charts.
    #[must_use]
    pub const fn chart_type(&self) -> ChartType {
        self.chart_type
    }

    /// Returns the current durable chart appearance without exposing Aeris Charts
    /// series/options internals to the desktop shell.
    #[must_use]
    pub fn appearance_settings(&self) -> ChartAppearanceSettings {
        self.appearance_intent
            .clone()
            .unwrap_or_else(|| self.engine.financial_appearance(0).unwrap_or_default())
    }

    /// The colors theme-following appearance and axis fields paint under the chart's
    /// platform theme.
    #[must_use]
    pub fn theme_defaults(&self) -> ChartThemeDefaults {
        self.palette.defaults().clone()
    }

    /// The durable axis colors.
    #[must_use]
    pub fn axis_appearance(&self) -> ChartAxisAppearance {
        self.axis_appearance.clone()
    }

    /// Applies durable axis colors without touching any other appearance.
    pub fn set_axis_appearance(&mut self, axis: &ChartAxisAppearance) -> bool {
        if self.axis_appearance == *axis {
            return false;
        }
        self.axis_appearance = axis.clone();
        self.apply_platform_chart_colors();
        self.invalidate_series_frame();
        self.mark_user_state_changed();
        true
    }

    /// The colors the primary series paints for its line, area and baseline controls, pinned
    /// or default, as `#RRGGBB` or `#RRGGBBAA` for the color picker.
    #[must_use]
    pub fn series_colors(&self) -> Option<ChartSeriesColors> {
        let colors = self.engine.financial_series_colors(0)?;
        let hex = |css: String| drawing_color_hex(&css).unwrap_or(css);
        Some(ChartSeriesColors {
            line: hex(colors.line),
            area_top: hex(colors.area_top),
            area_bottom: hex(colors.area_bottom),
            baseline_top: hex(colors.baseline_top),
            baseline_bottom: hex(colors.baseline_bottom),
        })
    }

    /// Applies host-authored series/canvas presentation in place. Market data,
    /// viewport state and provider ownership are untouched.
    pub fn set_appearance_settings(&mut self, appearance: &ChartAppearanceSettings) -> bool {
        let canvas_changed = self.apply_canvas_appearance_settings(appearance);
        let series_changed = self.apply_series_appearance_settings(appearance);
        if !canvas_changed && !series_changed {
            return false;
        }
        self.mark_user_state_changed();
        true
    }

    /// Applies only chart-canvas presentation. Primary-series options are left
    /// byte-for-byte untouched so a grid/crosshair edit cannot perturb price
    /// series styling such as area fills, candle colors, or line appearance.
    pub fn set_canvas_appearance_settings(&mut self, appearance: &ChartAppearanceSettings) -> bool {
        if self.apply_canvas_appearance_settings(appearance) {
            self.mark_user_state_changed();
            true
        } else {
            false
        }
    }

    /// Applies only primary-series presentation. Canvas options are left
    /// untouched so series edits cannot rewrite grid or crosshair styling.
    pub fn set_series_appearance_settings(&mut self, appearance: &ChartAppearanceSettings) -> bool {
        if self.apply_series_appearance_settings(appearance) {
            self.mark_user_state_changed();
            true
        } else {
            false
        }
    }

    /// The [`AerisTheme`] for overlays painted directly on this chart's canvas
    /// (legends, collapse toggle, trade bar, symbol mark). Adapts Light/Dark mode
    /// to custom chart canvas backgrounds by RGBA relative luminance while keeping
    /// the surrounding terminal chrome on the platform theme.
    #[must_use]
    pub fn canvas_overlay_theme(&self) -> AerisTheme {
        let background = self
            .appearance_intent
            .as_ref()
            .map_or(&aeris_charts_engine::AppearanceColor::Theme, |intent| {
                &intent.background_color
            });
        canvas_overlay_theme(&self.platform, background)
    }

    fn canvas_palette(&self, intent: &ChartAppearanceSettings) -> PresetPalette {
        let canvas_theme = canvas_overlay_theme(&self.platform, &intent.background_color);
        if (canvas_theme.preset, canvas_theme.mode) == (self.platform.preset, self.platform.mode) {
            self.palette.clone()
        } else {
            PresetPalette::for_platform(&canvas_theme)
        }
    }

    fn apply_canvas_appearance_settings(&mut self, appearance: &ChartAppearanceSettings) -> bool {
        let before = self.appearance_settings();
        let prev_canvas = self.canvas_overlay_theme();
        let intent = with_canvas_of(before.clone(), appearance);
        let next_canvas = canvas_overlay_theme(&self.platform, &intent.background_color);
        let canvas_mode_changed =
            (prev_canvas.preset, prev_canvas.mode) != (next_canvas.preset, next_canvas.mode);
        let painted = self.painted_appearance(&intent);
        if canvas_mode_changed {
            let time_labels = TimeAxisLabels::of(&self.engine);
            register_drawing_stamps(&mut self.engine, &next_canvas);
            self.engine.set_theme(chart_theme(next_canvas.mode));
            self.engine.apply_financial_canvas_appearance(&painted);
            self.engine.apply_financial_series_appearance(0, &painted);
            self.appearance_intent = Some(intent);
            self.apply_platform_chart_colors();
            apply_platform_chrome_contract(&mut self.engine, time_labels);
            self.sync_big_trades_options();
            self.redraw_session_profiles();
        } else {
            self.engine.apply_financial_canvas_appearance(&painted);
            self.appearance_intent = Some(intent);
            // A canvas edit rewrites the price-axis text, so the axis colors follow it.
            self.apply_platform_chart_colors();
        }
        let changed = before != self.appearance_settings();
        if changed || canvas_mode_changed {
            self.invalidate_series_frame();
        }
        changed
    }

    fn apply_series_appearance_settings(&mut self, appearance: &ChartAppearanceSettings) -> bool {
        let before = self.appearance_settings();
        let intent = with_canvas_of(appearance.clone(), &before);
        self.engine
            .apply_financial_series_appearance(0, &self.painted_appearance(&intent));
        self.appearance_intent = Some(intent);
        let changed = before != self.appearance_settings();
        if changed {
            self.invalidate_series_frame();
        }
        changed
    }

    /// What Aeris Charts paints for the user's `intent`: theme-following colors pinned to
    /// the canvas-adaptive preset palette. A hollow chart type is engine-owned (`CandleBody`)
    /// and derives nothing here.
    fn painted_appearance(&self, intent: &ChartAppearanceSettings) -> ChartAppearanceSettings {
        self.canvas_palette(intent).pin(intent)
    }

    /// Paints the user's appearance with its theme-following colors pinned to the current
    /// palette, keeping the user's own choice as the intent.
    fn sync_painted_appearance(&mut self) {
        let intent = self
            .appearance_intent
            .take()
            .unwrap_or_else(|| self.appearance_settings());
        let painted = self.painted_appearance(&intent);
        self.engine.apply_financial_canvas_appearance(&painted);
        self.engine.apply_financial_series_appearance(0, &painted);
        self.appearance_intent = Some(intent);
        self.apply_platform_chart_colors();
    }

    /// Repaints only the primary series colors without touching canvas or axis JSON options.
    fn sync_painted_series_appearance(&mut self) {
        let intent = self
            .appearance_intent
            .take()
            .unwrap_or_else(|| self.appearance_settings());
        let painted = self.painted_appearance(&intent);
        self.engine.apply_financial_series_appearance(0, &painted);
        self.appearance_intent = Some(intent);
    }

    /// Paints the platform-owned chart colors the typed appearance does not carry: a preset's
    /// layout colors and the axis colors. Aeris Charts resets them on every theme switch and
    /// canvas edit, so each of those repaints them.
    fn apply_platform_chart_colors(&mut self) {
        let intent = self.appearance_settings();
        let palette = self.canvas_palette(&intent);
        let defaults = palette.defaults();
        let text = effective_color(&intent.text_color, &defaults.text);
        let border = effective_color(&self.axis_appearance.border_color, &defaults.axis_border);
        let axis_text = effective_color(&self.axis_appearance.text_color, &text);
        let border_visible = self.axis_appearance.border_visible;
        let price_scale = serde_json::json!({
            "borderColor": border,
            "borderVisible": border_visible,
            "textColor": axis_text,
        });
        let mut patch = serde_json::json!({
            "leftPriceScale": price_scale,
            "rightPriceScale": price_scale,
            "timeScale": { "borderColor": border, "borderVisible": border_visible },
        });
        patch["layout"] = palette.layout_patch();
        if let Err(error) = self.engine.apply_options(&patch.to_string()) {
            diagnostic!("Aeris Charts rejected the platform chart colors: {error}");
        }
    }

    /// Restores Aeris Charts-owned styling through the chart engine's canonical reset API.
    /// Market data, viewport state, drawings, indicators, and other semantic state
    /// remain owned and preserved by Aeris Charts.
    pub fn reset_appearance_settings(&mut self) {
        let volume_visible = self.volume_visible();
        let time_labels = TimeAxisLabels::of(&self.engine);
        let prev_canvas = self.canvas_overlay_theme();
        self.engine.reset_style_to_defaults();
        self.appearance_intent = None;
        self.axis_appearance = ChartAxisAppearance::default();
        if (prev_canvas.preset, prev_canvas.mode) != (self.platform.preset, self.platform.mode) {
            register_drawing_stamps(&mut self.engine, &self.platform);
            self.engine.set_theme(chart_theme(self.platform.mode));
        }
        self.sync_painted_appearance();
        apply_platform_chrome_contract(&mut self.engine, time_labels);
        self.engine
            .set_candle_body(0, self.chart_type.candle_body());
        apply_product_series_style(&mut self.engine, self.chart_type);
        self.reapply_study_styles();
        // Volume colors are indicator settings, not chart appearance.
        self.apply_volume_style(volume_visible);
        self.invalidate_series_layout();
        self.mark_user_state_changed();
    }

    /// Applies a built-in Aeris Charts price-series kind without changing market data.
    pub fn set_chart_type(&mut self, chart_type: ChartType) {
        if self.chart_type == chart_type {
            return;
        }
        let previous = self.chart_type;
        self.chart_type = chart_type;
        self.reconfigure_order_flow();
        self.apply_price_series_kind_transition(previous);
        // An unfitted chart opens the footprint zoom on its first layout instead.
        if chart_type == ChartType::Footprint && self.fitted {
            self.engine.fit_footprint_viewport();
        }
        self.mark_user_state_changed();
    }

    /// Returns the stable configured crosshair mode, excluding pointer position
    /// and temporary modifier-driven OHLC magnet state.
    #[must_use]
    pub fn crosshair_mode(&self) -> u8 {
        self.engine.configured_crosshair_mode()
    }

    /// Returns the engine-resolved height of the visible time-axis strip.
    pub fn time_axis_height(&self) -> f32 {
        self.engine.time_axis_height().to_f32().unwrap_or(0.0)
    }

    /// Drains host-facing alert-create requests produced by Aeris Charts'
    /// crosshair action chip.
    pub fn take_alert_create_requests(&mut self) -> Vec<AlertCreateRequest> {
        self.engine.take_alert_create_requests()
    }

    /// Drains host-facing alert-remove requests produced by Aeris Charts'
    /// alert-line remove pill or keyboard deletion.
    pub fn take_alert_remove_requests(&mut self) -> Vec<AlertRemoveRequest> {
        self.engine.take_alert_remove_requests()
    }

    /// Replaces the chart trading layer from host-authoritative runtime state.
    ///
    /// # Errors
    /// Returns the chart engine validation error when the snapshot is malformed or over capacity.
    pub fn set_trading_snapshot(&mut self, mut snapshot: TradingSnapshot) -> Result<(), String> {
        // Aeris Charts snaps drawings to the instrument tick and otherwise falls back to the
        // display precision, so a projection without an account still names the chart's tick.
        if snapshot.instrument.tick_size.is_none() {
            snapshot.instrument.tick_size = Some(self.price_tick_size());
        }
        if self.engine.trading_snapshot() == snapshot {
            return Ok(());
        }
        self.engine
            .set_trading_snapshot(snapshot)
            .map_err(|error| error.to_string())?;
        self.invalidate_series_frame();
        Ok(())
    }

    /// Applies the host's order-line extension preference without changing trading state.
    ///
    /// # Errors
    /// Returns a chart engine style validation error.
    pub fn set_order_lines_extend_left(&mut self, extend: bool) -> Result<bool, String> {
        if self.engine.trading_style().extend_lines_left == extend {
            return Ok(false);
        }
        self.engine
            .apply_trading_style(aeris_charts_engine::TradingStyleOptions {
                extend_lines_left: Some(extend),
                ..Default::default()
            })
            .map_err(|error| error.to_string())?;
        self.invalidate_series_frame();
        Ok(true)
    }

    #[must_use]
    pub fn order_lines_extend_left(&self) -> bool {
        self.engine.trading_style().extend_lines_left
    }

    /// Replaces transient, host-owned event markers and time windows.
    ///
    /// # Errors
    /// Returns the engine validation error when an overlay is malformed or exceeds its caps.
    pub fn set_host_overlay(
        &mut self,
        snapshot: aeris_charts_engine::HostOverlaySnapshot,
    ) -> Result<(), String> {
        self.engine
            .set_host_overlay(snapshot)
            .map_err(|error| error.to_string())?;
        self.invalidate_series_frame();
        Ok(())
    }

    /// Returns the current transient host overlay projection.
    #[must_use]
    pub fn host_overlay(&self) -> aeris_charts_engine::HostOverlaySnapshot {
        self.engine.host_overlay().clone()
    }

    /// Replaces transient host-owned session-plan price levels.
    ///
    /// Plan levels do not enter Aeris Charts drawing persistence and are restored
    /// automatically whenever the host replaces the primary price series.
    ///
    /// # Errors
    /// Returns an error for invalid or over-capacity levels, or when a
    /// non-empty projection has no primary right-hand price series.
    pub fn replace_session_plan_levels(
        &mut self,
        levels: Vec<(f64, String)>,
    ) -> Result<(), String> {
        if levels.len() > MAXIMUM_SESSION_PLAN_LEVELS {
            return Err("session plan level projection exceeds its capacity".to_string());
        }
        if levels.iter().any(|(price, label)| {
            !price.is_finite() || *price <= 0.0 || label.trim().is_empty() || label.len() > 64
        }) {
            return Err("session plan level projection is invalid".to_string());
        }
        if levels == self.session_plan_levels {
            return Ok(());
        }
        if !levels.is_empty()
            && self
                .primary_series_id_on_scale(0, PriceScaleTarget::Right)
                .is_none()
        {
            return Err("session plan levels require a primary price series".to_string());
        }
        self.remove_session_plan_price_lines();
        self.session_plan_levels = levels;
        self.install_session_plan_price_lines();
        self.invalidate_series_frame();
        Ok(())
    }

    /// Returns the current transient session-plan price-level projection.
    #[must_use]
    pub fn session_plan_levels(&self) -> &[(f64, String)] {
        &self.session_plan_levels
    }

    /// Drains chart trading intents for the host's single command path.
    pub fn take_trading_intents(&mut self) -> Vec<TradingIntent> {
        self.engine.take_trading_intents()
    }

    /// Returns the chart's current host-projected trading snapshot.
    #[must_use]
    pub fn trading_snapshot(&self) -> TradingSnapshot {
        self.engine.trading_snapshot()
    }

    /// Resolves one host command acknowledgement or rejection.
    pub fn resolve_trading_intent(&mut self, sequence: u32, accepted: bool) -> bool {
        self.engine.resolve_trading_intent(sequence, accepted)
    }

    /// Replaces the chart-local alert indicators from host-authoritative state.
    ///
    /// # Errors
    /// Returns an error when Aeris Charts rejects invalid or over-capacity lines.
    pub fn replace_price_alert_lines(&mut self, snapshot: AlertSnapshot) -> Result<(), String> {
        self.engine
            .set_alert_snapshot(snapshot)
            .map_err(|error| error.to_string())?;
        self.invalidate_series_frame();
        Ok(())
    }

    /// Reports whether the instrument's market session is trading. A closed session hides the
    /// candle-close countdown; the user's countdown preference is unchanged.
    pub fn set_market_trading(&mut self, trading: bool) {
        self.engine.set_bar_countdown_active(trading);
        self.invalidate_series_frame();
    }

    /// Applies one stable Aeris Charts crosshair mode.
    pub fn set_crosshair_mode(&mut self, mode: u8) -> bool {
        if !self.engine.set_configured_crosshair_mode(mode) {
            return false;
        }
        self.mark_user_state_changed();
        true
    }

    /// Which parts of the legend show.
    #[must_use]
    pub const fn legend_options(&self) -> ChartLegendOptions {
        self.legend_options
    }

    /// Shows or hides parts of the legend. Returns whether anything changed.
    pub fn set_legend_options(&mut self, options: ChartLegendOptions) -> bool {
        if self.legend_options == options {
            return false;
        }
        self.legend_options = options;
        self.mark_user_state_changed();
        true
    }

    /// Folds the price pane's indicator rows behind the legend toggle, or unfolds them.
    pub(super) fn toggle_indicator_legend_collapsed(&mut self) -> bool {
        let mut options = self.legend_options;
        options.indicators_collapsed = !options.indicators_collapsed;
        self.set_legend_options(options)
    }

    /// Selected IANA display time zone. Canonical chart timestamps remain UTC.
    #[must_use]
    pub fn time_zone_id(&self) -> &'static str {
        self.engine.time_zone_id()
    }

    /// TradingView-parity time zones exposed by Aeris Charts.
    #[must_use]
    pub const fn supported_time_zones() -> &'static [&'static str] {
        aeris_charts_engine::TRADINGVIEW_TIME_ZONES
    }

    /// Current DST-aware UTC-offset badge for a supported IANA identifier.
    ///
    /// The offset is resolved for the supplied UTC instant rather than being stored as a static
    /// property, so zones that observe daylight saving time remain accurate throughout the year.
    #[must_use]
    pub fn time_zone_badge_label(time_zone: &str, utc_seconds: i64) -> Option<String> {
        let zone = aeris_charts_engine::ChartTimeZone::parse(time_zone)?;
        let parts = zone.local_parts(utc_seconds)?;
        Some(format_utc_offset(parts.offset_seconds))
    }

    /// `HH:MM` wall time of a UTC instant in a supported IANA zone, for host surfaces such as
    /// the header market-hours tooltip that must read in the chart's selected zone.
    #[must_use]
    pub fn time_zone_wall_time_label(time_zone: &str, utc_seconds: i64) -> Option<String> {
        let parts =
            aeris_charts_engine::ChartTimeZone::parse(time_zone)?.local_parts(utc_seconds)?;
        Some(format!("{:02}:{:02}", parts.hour, parts.minute))
    }

    /// UTC offset of a supported IANA zone at a UTC instant, for host surfaces such as the
    /// trading report that group times by the chart's calendar days and hours.
    #[must_use]
    pub fn time_zone_offset_seconds(time_zone: &str, utc_seconds: i64) -> Option<i32> {
        let parts =
            aeris_charts_engine::ChartTimeZone::parse(time_zone)?.local_parts(utc_seconds)?;
        Some(parts.offset_seconds)
    }

    /// Applies a selected IANA display time zone and records it as durable presentation state.
    ///
    /// # Errors
    /// Returns an error when Aeris Charts rejects the supplied time-zone identifier.
    pub fn set_time_zone(&mut self, time_zone: &str) -> Result<bool, String> {
        let changed = self.engine.set_time_zone(time_zone)?;
        if changed {
            self.invalidate_series_layout();
            self.mark_user_state_changed();
        }
        Ok(changed)
    }

    /// Clock text for the selected zone using the same TradingView-style UTC-offset notation as
    /// the selector menu. Kept instant-addressable so the selected-state presentation is testable
    /// across DST boundaries.
    #[must_use]
    pub fn time_zone_clock_label_at(&self, utc_seconds: i64) -> String {
        Self::time_zone_clock_label_for(self.engine.time_zone_id(), utc_seconds)
    }

    /// Clock text for any supported zone, so host chrome can show the selected zone's time
    /// before a chart exists.
    #[must_use]
    pub fn time_zone_clock_label_for(time_zone: &str, utc_seconds: i64) -> String {
        let Some(zone) = aeris_charts_engine::ChartTimeZone::parse(time_zone) else {
            return "--:--:--".to_string();
        };
        let Some(parts) = zone.local_parts(utc_seconds) else {
            return "--:--:--".to_string();
        };
        let badge = Self::time_zone_badge_label(time_zone, utc_seconds)
            .unwrap_or_else(|| "UTC".to_string());
        format!(
            "{:02}:{:02}:{:02} {badge}",
            parts.hour, parts.minute, parts.second
        )
    }

    /// Calendar date and wall time of a UTC instant in the selected chart time zone, for host
    /// surfaces such as trade history that must read in the same zone as the time axis.
    #[must_use]
    pub fn time_zone_date_time_label_at(&self, utc_seconds: i64) -> String {
        let parts = aeris_charts_engine::ChartTimeZone::parse(self.engine.time_zone_id())
            .and_then(|zone| zone.local_parts(utc_seconds));
        parts.map_or_else(
            || "----------".to_string(),
            |parts| {
                format!(
                    "{} {:02}:{:02}:{:02}",
                    platform_date_label(parts.year, parts.month, parts.day),
                    parts.hour,
                    parts.minute,
                    parts.second
                )
            },
        )
    }

    /// Revision of the one-second presentation clock, separate from durable user state.
    #[must_use]
    pub const fn clock_revision(&self) -> u64 {
        self.clock_revision
    }

    /// Monotonic revision of durable user-authored presentation state, including every committed
    /// Aeris Charts drawing edit.
    #[must_use]
    pub fn user_state_revision(&self) -> u64 {
        self.user_state_revision
            .wrapping_add(self.drawing_revision())
    }

    /// Monotonic revision of committed Aeris Charts drawings alone: creates, edits, locks,
    /// clears, imports, undo and redo.
    #[must_use]
    pub fn drawing_revision(&self) -> u64 {
        self.engine.drawing_revision()
    }

    fn mark_user_state_changed(&mut self) {
        self.user_state_revision = self.user_state_revision.saturating_add(1);
    }

    /// Every committed drawing as an Aeris Charts drawings document, whose anchors carry the
    /// exchange time they denote so another interval or history window restores them in place.
    ///
    /// # Errors
    ///
    /// Returns an error if Aeris Charts cannot serialize its bounded drawing state.
    pub fn export_drawings_json(&self) -> Result<String, String> {
        self.engine
            .export_drawings_json()
            .map_err(|error| error.to_string())
    }

    /// Replaces every drawing with an Aeris Charts drawings document, after indicator panes
    /// have been recreated. Aeris Charts treats this as a restore, not an undoable edit.
    ///
    /// # Errors
    ///
    /// Returns an error, leaving the drawings untouched, when Aeris Charts rejects the document.
    pub fn import_drawings_json(&mut self, json: &str) -> Result<(), String> {
        self.engine
            .import_drawings_json(json)
            .map_err(|error| error.to_string())?;
        self.invalidate_series_layout();
        Ok(())
    }

    fn apply_price_series_kind(&mut self) {
        self.remove_session_plan_price_lines();
        install_product_price_series(&mut self.engine, self.chart_type, &self.product_bars);
        self.sync_painted_appearance();
        self.install_session_plan_price_lines();
        self.sync_brushable_interaction();
        self.redraw_session_profiles();
        self.invalidate_series_layout();
    }

    fn apply_price_series_kind_transition(&mut self, previous: ChartType) {
        let data_changed =
            previous == ChartType::Footprint || self.chart_type == ChartType::Footprint;
        if data_changed {
            self.remove_session_plan_price_lines();
            install_product_price_series(&mut self.engine, self.chart_type, &self.product_bars);
        } else {
            apply_product_series_kind(&mut self.engine, self.chart_type);
        }
        self.sync_painted_series_appearance();
        if data_changed {
            self.install_session_plan_price_lines();
        }
        self.sync_brushable_interaction();
        self.sync_session_profiles_for_chart_type(previous);
        self.invalidate_series_layout();
    }

    fn remove_session_plan_price_lines(&mut self) {
        for id in self.session_plan_price_line_ids.drain(..) {
            self.engine.remove_price_line(id);
        }
    }

    fn install_session_plan_price_lines(&mut self) {
        let Some(series_id) = self.primary_series_id_on_scale(0, PriceScaleTarget::Right) else {
            return;
        };
        let color = export::chart_color(self.platform.colors.session_plan_level);
        for (price, label) in &self.session_plan_levels {
            let title = tr!(chart_ui::SESSION_PLAN_LINE, label = label);
            let id = self.engine.create_price_line(
                series_id,
                *price,
                color,
                1,
                LineStyle::Dashed,
                &title,
            );
            self.session_plan_price_line_ids.push(id);
        }
    }

    /// Brushable Area is the Aeris Charts brushable-area composition over the product Area series.
    /// Shift+drag compares a range so a plain drag still pans the chart.
    fn sync_brushable_interaction(&mut self) {
        let wanted = self.chart_type == ChartType::BrushableArea;
        if wanted == self.engine.is_brushable_area(0) {
            return;
        }
        let options = wanted.then_some(DeltaTooltipOptions {
            requires_shift_drag: true,
            ..DeltaTooltipOptions::default()
        });
        let applied = self.engine.set_brushable_area(0, options);
        debug_assert!(
            applied,
            "the product Area series accepts the brushable area"
        );
    }

    fn prepare_frame(
        &mut self,
        (width, height, scale_factor): (f32, f32, f32),
        force_layout: bool,
        fit_content: bool,
        measure: impl Fn(&str, bool) -> f64 + Copy,
        countdown_measure: impl Fn(&str, bool) -> f64 + Copy,
    ) -> aeris_charts_engine::FinancialFramePreparation {
        self.engine.prepare_financial_frame_with_measure(
            aeris_charts_engine::FinancialFrameRequest {
                width: f64::from(width),
                height: f64::from(height),
                dpr: f64::from(scale_factor),
                force_layout,
                allow_axis_shrink: force_layout,
                force_frame: false,
                force_axis: false,
                layout_only: false,
                fit_content,
                frame: &mut self.frame,
                axis_frame: None,
                axis_primitives: Some(&mut self.axis_prims),
            },
            measure,
            countdown_measure,
        )
    }

    /// Opens a freshly installed market: a footprint at its cluster zoom on the live edge,
    /// any other chart type on its latest bars.
    fn open_initial_viewport(&mut self) -> bool {
        if self.chart_type == ChartType::Footprint {
            self.engine.fit_footprint_viewport();
            return true;
        }
        self.narrow_to_initial_window()
    }

    /// Opens a freshly installed market on its latest bars instead of fitting everything
    /// loaded. Older history is indicator warm-up and back-scroll runway, so long studies
    /// are already converged at the visible left edge.
    fn narrow_to_initial_window(&mut self) -> bool {
        let Some((left, right)) = self.engine.visible_logical_range() else {
            return false;
        };
        if right - left <= INITIAL_VISIBLE_BARS {
            return false;
        }
        self.engine
            .set_visible_logical_range(right - INITIAL_VISIBLE_BARS, right);
        true
    }

    fn invalidate_series_layout(&mut self) {
        self.invalidate_series_frame();
        self.layout_dirty = true;
    }

    fn rebuild(
        &mut self,
        width: f32,
        height: f32,
        scale_factor: f32,
        mutation: SeriesMutation,
        window: &Window,
    ) -> bool {
        #[cfg(not(feature = "diagnostics"))]
        let _ = mutation;
        install_text_metrics(&mut self.engine, window);
        self.input.prepare_frame(&mut self.engine);
        #[cfg(feature = "diagnostics")]
        let rebuild_started = Instant::now();
        self.pin_host_clock();
        let dimensions = (width, height, scale_factor);
        let dimensions_changed = self.built_for != dimensions;
        if dimensions_changed {
            self.built_for = dimensions;
        }

        let layout = self.engine.options.get().layout.clone();
        let typography = platform_typography();
        let font_size = layout.font_size.to_f32().unwrap_or(12.0);
        let measure = |text: &str, bold: bool| {
            let weight = if bold {
                typography.weight(TypographyRole::Emphasis)
            } else {
                typography.weight(TypographyRole::Normal)
            };
            f64::from(
                measure_text(window, text, &layout.font_family, font_size, weight, false).width,
            )
        };
        let countdown_font_size = self.engine.countdown_font_size().to_f32().unwrap_or(10.0);
        let countdown_measure = |text: &str, bold: bool| {
            let weight = if bold {
                typography.weight(TypographyRole::Emphasis)
            } else {
                typography.weight(TypographyRole::Normal)
            };
            f64::from(
                measure_text(
                    window,
                    text,
                    &layout.font_family,
                    countdown_font_size,
                    weight,
                    false,
                )
                .width,
            )
        };

        self.sync_pane_heights();
        let fit_content = !self.fitted;
        let force_layout = self.layout_dirty;
        let mut preparation = self.prepare_frame(
            dimensions,
            force_layout,
            fit_content,
            measure,
            countdown_measure,
        );
        // The fit needs the laid-out width, so a freshly installed market that holds
        // more than its opening window is narrowed and laid out once more.
        if fit_content && preparation.layout_recomputed && self.open_initial_viewport() {
            preparation = self.prepare_frame(dimensions, true, false, measure, countdown_measure);
        }
        if !preparation.frame_built {
            return false;
        }
        if preparation.dpr_changed {
            self.renderer.invalidate_caches();
        }
        if preparation.layout_recomputed {
            self.layout_dirty = false;
            self.fitted = true;
        }
        #[cfg(feature = "diagnostics")]
        let layout_recomputed = preparation.layout_recomputed;
        let legend_layout_changed = self.sync_legend_pane_layout();
        #[cfg(feature = "diagnostics")]
        {
            let elapsed = rebuild_started.elapsed();
            if self.live_evidence_enabled && self.live_evidence_rebuilds < 256 {
                self.live_evidence_rebuilds = self.live_evidence_rebuilds.saturating_add(1);
                diagnostic!(
                    "AERIS_CHART_REBUILD {{\"micros\":{},\"layout\":{},\"data\":\"{}\"}}",
                    elapsed.as_micros(),
                    layout_recomputed,
                    mutation.label()
                );
            }
            if elapsed.as_millis() >= 4 {
                diagnostic!(
                    "chart rebuild: {} ms (layout={})",
                    elapsed.as_millis(),
                    layout_recomputed
                );
            }
        }
        legend_layout_changed
    }

    fn paint(&mut self, bounds: Bounds<gpui::Pixels>, window: &mut Window, cx: &mut App) {
        #[cfg(feature = "diagnostics")]
        let paint_started = Instant::now();
        let viewport = AerisViewport::from_bounds(
            bounds.origin.x.into(),
            bounds.origin.y.into(),
            bounds.size.width.into(),
            bounds.size.height.into(),
        );
        let prepared = PreparedAerisFrame::from_engine(&self.frame, &self.engine)
            .with_axis(&self.axis_prims, &[]);
        if let Err(error) =
            self.renderer
                .paint_frame(&prepared, viewport, window.scale_factor(), window, cx)
        {
            diagnostic!("Aeris Charts frame skipped: {error}");
        }
        #[cfg(feature = "diagnostics")]
        {
            let elapsed = paint_started.elapsed();
            if elapsed.as_millis() >= 4 {
                diagnostic!("chart paint: {} ms", elapsed.as_millis());
            }
        }
    }
}

fn format_utc_offset(offset_seconds: i32) -> String {
    if offset_seconds == 0 {
        return "UTC".to_string();
    }
    let sign = if offset_seconds < 0 { '-' } else { '+' };
    let total_minutes = offset_seconds.unsigned_abs() / 60;
    let hours = total_minutes / 60;
    let minutes = total_minutes % 60;
    if minutes == 0 {
        format!("UTC{sign}{hours}")
    } else {
        format!("UTC{sign}{hours}:{minutes:02}")
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Default for AerisChartView {
    fn default() -> Self {
        Self::new()
    }
}

impl Render for AerisChartView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // A display-language switch refreshes the window, so the next render follows it.
        sync_chart_language(&mut self.engine, self.product_series.volume);
        self.schedule_clock_tick(cx);
        // Kinetic coasts, held keyboard pans, and animated scrolls advance once per frame.
        if self.engine.input_animating() {
            window.request_animation_frame();
        }
        let mutation = self.apply_pending_data();
        let entity: Entity<Self> = cx.entity();
        let prepaint_entity = entity.clone();
        let hover_entity = entity.clone();
        let focus_handle = self
            .focus_handle
            .get_or_insert_with(|| cx.focus_handle())
            .clone();
        let canvas_theme = self.canvas_overlay_theme();
        let legends = chart_legend_layers(
            &entity,
            &self.legend_presentation(),
            &self.legend_panes,
            self.active_legend_item,
            &canvas_theme,
            self.asset_loading.is_present(),
            LegendHostContent {
                accessory: self.legend_accessory.as_ref(),
                symbol_mark: self
                    .legend_symbol_mark
                    .as_ref()
                    .filter(|_| self.legend_options.symbol_logo),
            },
        );

        div()
            .id(("aeris_chart_surface", cx.entity_id()))
            .relative()
            .size_full()
            .font_family(platform_font_family())
            .font_weight(gpui::FontWeight(f32::from(
                platform_typography().weight(TypographyRole::Normal),
            )))
            .cursor(self.cursor_style())
            .track_focus(&focus_handle)
            .key_context("AerisChart")
            .on_hover(move |hovered, _, cx| {
                if !*hovered {
                    hover_entity.update(cx, AerisChartView::on_pointer_left);
                }
            })
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::on_context_menu))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up_out))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_modifiers_changed(cx.listener(Self::on_modifiers_changed))
            .on_scroll(cx.listener(Self::on_scroll_wheel))
            .on_pinch(cx.listener(Self::on_pinch))
            .on_key_down(cx.listener(Self::on_key_down))
            .on_key_up(cx.listener(Self::on_key_up))
            .child(
                canvas(
                    move |bounds: Bounds<gpui::Pixels>, window, cx| {
                        let width = bounds.size.width.into();
                        let height = bounds.size.height.into();
                        let scale_factor = window.scale_factor();
                        prepaint_entity.update(cx, |chart, chart_cx| {
                            chart.viewport_bounds = bounds;
                            chart.input.set_canvas_bounds(bounds);
                            if chart.rebuild(width, height, scale_factor, mutation, window) {
                                chart_cx.notify();
                            }
                            chart.emit_input_events(chart_cx);
                            // The frame's input tick can arm a new deadline (the text caret
                            // blink does); without a wake for it the caret never toggles.
                            if chart.input_wake.is_none() {
                                chart.schedule_input_wake(chart_cx);
                            }
                        });
                        bounds
                    },
                    move |_bounds: Bounds<gpui::Pixels>, prepainted, window, cx| {
                        entity.update(cx, |chart, cx| {
                            chart.paint(prepainted, window, cx);
                        });
                    },
                )
                .size_full(),
            )
            .children(legends)
    }
}

#[cfg(test)]
mod tests;

mod drawing_stamps;
pub use drawing_stamps::ChartDrawingStamp;
use drawing_stamps::register_drawing_stamps;
mod drawings;
pub use drawings::{
    ChartDrawingAnchorError, ChartDrawingAnchorText, ChartDrawingSettings, drawing_color_hex,
};
mod bar_replay;
pub use bar_replay::{
    ChartReplayBar, ChartReplayCommand, ChartReplayError, ChartReplayResume, ChartReplaySession,
    ChartReplayState,
};
mod builtin_indicators;
pub use builtin_indicators::BuiltinIndicator;
mod export;
mod history;
mod host_events;
use host_events::SelectionRemoval;
pub use host_events::{ChartContextKind, ChartContextRequest, ChartHostEvent};
mod indicators;
mod input;
mod legend;
use legend::{
    IndicatorLegendToggle, LEGEND_INSET, LEGEND_MAX_WIDTH, LEGEND_ROW_HEIGHT, LegendHostContent,
    LegendItem, LegendPaneLayout, LegendPresence, LegendPresentation, LegendRow, LegendValue,
    chart_legend_layers,
};
mod order_book_depth;
use order_book_depth::OrderBookDepthState;
mod depth_heatmap;
use depth_heatmap::DepthHeatmapState;
mod open_interest;
use open_interest::{OPEN_INTEREST_STUDY_ID, OpenInterestChartState};
mod liquidations;
pub use liquidations::ChartLiquidationSample;
use liquidations::{LIQUIDATIONS_STUDY_ID, LiquidationsChartState};
mod order_flow;
mod palette;
pub use palette::{ChartAxisAppearance, ChartThemeDefaults};
mod pane_heights;
mod price_axis_menu;
use palette::{PresetPalette, canvas_overlay_theme, chart_theme, effective_color};
pub use pane_heights::{ChartPaneContent, ChartPaneHeight};
use price_axis_menu::price_format_min_move;
pub use price_axis_menu::{PriceAxisMenuAction, PriceAxisMenuState};
mod session_profiles;
pub use session_profiles::{
    ChartTradingSession, SessionProfileKind, SessionProfileSettings, SessionVolumeProfileSettings,
    TpoCells, TpoSettings, TradingSessionCalendar,
};
mod studies;
pub use studies::{
    ChartStudyUpdateBadge, ChartStudyValueFormat, DEFAULT_STUDY_LINE_WIDTH,
    MAXIMUM_STUDY_LINE_WIDTH,
};

/// Active main-pane pixel geometry and Y-scale parameters for `super::viewport::*` studies.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ChartViewportGeometry {
    pub pane_width_px: f64,
    pub pane_height_px: f64,
    pub dpr: f64,
    pub price_min: f64,
    pub price_max: f64,
    pub is_log_scale: bool,
    pub bar_spacing_px: f64,
    pub x_bar0_px: f64,
}

/// Active chart theme palette (packed `0xRRGGBBAA` `u32` channels) for `super::theme::*` studies.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ChartThemePalette {
    pub is_dark: bool,
    pub bg_rgba: u32,
    pub surface_rgba: u32,
    pub fg_rgba: u32,
    pub muted_fg_rgba: u32,
    pub grid_rgba: u32,
    pub bull_rgba: u32,
    pub bear_rgba: u32,
    pub accent_rgba: u32,
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn theme_color_rgba_u32(color: ThemeColor) -> u32 {
    let r = (color.red().clamp(0.0, 1.0) * 255.0).round() as u8;
    let g = (color.green().clamp(0.0, 1.0) * 255.0).round() as u8;
    let b = (color.blue().clamp(0.0, 1.0) * 255.0).round() as u8;
    let a = (color.alpha().clamp(0.0, 1.0) * 255.0).round() as u8;
    u32::from_be_bytes([r, g, b, a])
}
