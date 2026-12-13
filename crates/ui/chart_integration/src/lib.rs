//! `Aeris` host integration for Aeris Charts' existing GPUI backend.
//!
//! Aeris Charts owns chart state, layout, scales, interactions, frames, and rendering.
//! This crate only negotiates GPUI window geometry and submits the resulting
//! immutable chart frame to `aeris_charts_render_gpui`.

mod bridge;
mod engine_bridge;
pub mod feed;
mod general_chart;
mod provenance;
mod saved_drawings;
mod trading_projection;
mod view;
mod workspace;

pub use aeris_charts_engine::ChartTheme as AerisChartTheme;
pub use aeris_charts_engine::{
    AggressorSide as ChartAggressorSide, AlertCondition as ChartAlertCondition,
    AlertCreateRequest as ChartAlertCreateRequest, AlertFrequency as ChartAlertFrequency,
    AlertId as ChartAlertId, AlertLine as ChartAlertLine, AlertLineStatus as ChartAlertLineStatus,
    AlertPriceScale as ChartAlertPriceScale, AlertRemoveRequest as ChartAlertRemoveRequest,
    AlertSnapshot as ChartAlertSnapshot, ChartSyncEvent, ChartSyncEventKind, CrosshairSyncPosition,
    DEFAULT_TIME_ZONE, ExecutionId as ChartExecutionId, ExecutionKind as ChartExecutionKind,
    ExecutionMarkerShape as ChartExecutionMarkerShape, HostEventMarker as ChartHostEventMarker,
    HostOverlaySnapshot as ChartHostOverlaySnapshot, HostTimeWindow as ChartHostTimeWindow,
    InstrumentMetadata as ChartInstrumentMetadata, OrderId as ChartOrderId,
    OrderKind as ChartOrderKind, OrderRole as ChartOrderRole, OrderSide as ChartOrderSide,
    OrderStatus as ChartOrderStatus, PositionId as ChartPositionId,
    PositionSide as ChartPositionSide, ReplayPhase as ChartReplayPhase,
    ReplayStep as ChartReplayStep, TRADINGVIEW_TIME_ZONES,
    TradingAnnotation as ChartTradingAnnotation,
    TradingAnnotationPlacement as ChartTradingAnnotationPlacement,
    TradingAnnotationTone as ChartTradingAnnotationTone, TradingExecution as ChartTradingExecution,
    TradingGroupId as ChartTradingGroupId, TradingIntent as ChartTradingIntent,
    TradingIntentAction as ChartTradingIntentAction, TradingPosition as ChartTradingPosition,
    TradingPriceScale as ChartTradingPriceScale, TradingSnapshot as ChartTradingSnapshot,
    VisibleTimeRangeSync, WorkingOrder as ChartWorkingOrder,
};
pub use aeris_charts_engine::{
    AppearanceColor as ChartAppearanceColor, FinancialThemeColors as ChartThemeColors,
    HostEditId as ChartHostEditId, IndicatorChromeOptions as ChartIndicatorChrome,
};
pub use aeris_charts_engine::{
    DrawingAnchorDescriptor as ChartDrawingAnchorDescriptor, DrawingId as ChartDrawingId,
    DrawingInterval as ChartDrawingInterval, DrawingIntervalUnit as ChartDrawingIntervalUnit,
    DrawingIntervalVisibility as ChartDrawingIntervalVisibility,
    DrawingLabelMetric as ChartDrawingLabelMetric, DrawingLabelOptions as ChartDrawingLabelOptions,
    DrawingLevel as ChartDrawingLevel, DrawingPropertyDescriptor as ChartDrawingProperty,
    DrawingPropertyGroup as ChartDrawingPropertyGroup,
    DrawingPropertySchema as ChartDrawingPropertySchema,
    DrawingPropertyType as ChartDrawingPropertyType, MAX_DRAWING_LEVELS, MAX_DRAWING_NAME_BYTES,
    MAX_DRAWING_TEMPLATE_BYTES, MAX_DRAWING_TEMPLATES,
    normalize_drawing_text as normalize_chart_drawing_text,
};
/// The keys a focused chart consumes; desktop shortcuts must stay off them.
pub use aeris_charts_render_gpui::input::chart_keystrokes;
pub use bridge::ChartBridgeMetrics;
pub use feed::ReplayRecoveryCommand;
pub use general_chart::{GeneralCurveChart, GeneralCurveSpec};
pub use saved_drawings::saved_drawings_document;
pub use trading_projection::chart_order_status;
pub use view::{
    AerisChartView, ChartAppearanceSettings, ChartAxisAppearance, ChartColor, ChartContextKind,
    ChartContextRequest, ChartDrawingAnchorError, ChartDrawingAnchorText, ChartDrawingKind,
    ChartDrawingSettings, ChartDrawingStamp, ChartHostEvent, ChartIndicator, ChartIndicatorError,
    ChartIndicatorState, ChartLegendOptions, ChartPaneContent, ChartPaneHeight, ChartReplayBar,
    ChartReplayCommand, ChartReplayError, ChartReplayResume, ChartReplaySession, ChartReplayState,
    ChartSeriesColors, ChartSettingsRequest, ChartStudyCandleBar, ChartStudyFill,
    ChartStudyHorizontalAnchor, ChartStudyInputRequirements, ChartStudyInputStream,
    ChartStudyLabelPlacement, ChartStudyLabelShape, ChartStudyLevel, ChartStudyLineStyle,
    ChartStudyOutputDescriptor, ChartStudyOutputError, ChartStudyOutputPresentation,
    ChartStudyPaneTarget, ChartStudyPlotKind, ChartStudyPointStyle, ChartStudyScaleTarget,
    ChartStudySceneBox, ChartStudySceneCircle, ChartStudySceneDelta, ChartStudySceneLabel,
    ChartStudySceneLine, ChartStudySceneLineFill, ChartStudySceneObject, ChartStudyScenePolyline,
    ChartStudySceneTable, ChartStudySceneTableCell, ChartStudyTablePosition, ChartStudyTextAlign,
    ChartStudyTextOverflow, ChartStudyTextSize, ChartStudyTextVAlign, ChartStudyThresholdRegion,
    ChartThemeDefaults, ChartThemePalette, ChartType, ChartViewportGeometry, DrawingsLockSummary,
    FootprintDisplayMode, FootprintExtension, OrderFlowAggregation, OrderFlowApplyError,
    OrderFlowDefaultColors, OrderFlowSettings, OrderFlowStream, OrderFlowTapeChange,
    OrderFlowTrade, PriceAxisMenuAction, PriceAxisMenuState, VolumeAverageKind,
    VolumeAverageSettings, VolumeDefaultColors, VolumePlacement, VolumeSettings, chart_color_hex,
    drawing_color_hex,
};
pub use view::{
    ChartStudyCandleStyle, ChartStudyOutputId, ChartStudyUpdateBadge, ChartStudyValueFormat,
    DEFAULT_STUDY_LINE_WIDTH, MAXIMUM_STUDY_LINE_WIDTH,
};
pub use view::{
    ChartTradingSession, SessionProfileKind, SessionProfileSettings, SessionVolumeProfileSettings,
    TpoCells, TpoSettings, TradingSessionCalendar,
};
pub use workspace::{AerisChartWorkspace, ChartSplitDirection, ChartWorkspaceLayout};
