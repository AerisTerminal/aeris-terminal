//! Phase L WebAssembly Sandbox Runtime (`wasmi` 2.x).
//!
//! Compiles, validates, and executes user-authored `.wasm` study artifacts against
//! `STUDY_SANDBOX_ABI_VERSION = 1` with:
//! - Zero host imports (no WASI, filesystem, network, clock, or environment authority).
//! - Deterministic instruction fuel metering (`Config::consume_fuel(true)`).
//! - Strict linear memory and table ceilings (`StoreLimitsBuilder`).
//! - Direct `NativeStudyProgram` bridge so admitted `.wasm` studies run inside
//!   `StudyRuntime` with full transactional rollback and generation fencing.

use crate::sandbox::{
    MAXIMUM_SANDBOX_ARTIFACT_BYTES, STUDY_SANDBOX_ABI_VERSION, StudySandboxColumnarBars,
    StudySandboxLimits,
};
use crate::{
    AggressorSide, BarPeriod, BarSeriesKey, MAXIMUM_STUDY_ALERT_MESSAGE_BYTES,
    MAXIMUM_STUDY_ALERTS_PER_WAVE, MAXIMUM_STUDY_EDGE_MILLIPX, MAXIMUM_STUDY_IDENTIFIER_BYTES,
    MAXIMUM_STUDY_POLYLINE_POINTS, MAXIMUM_STUDY_SCENE_OBJECTS, MAXIMUM_STUDY_SCENE_TEXT_BYTES,
    MAXIMUM_STUDY_TABLE_CELLS, NativeStudyProgram, STUDY_EDGE_PX_SCALE, StudyAlertEvent,
    StudyAlertFrequency, StudyBoxObject, StudyCandleBar, StudyColor, StudyExecutionContext,
    StudyFillSpec, StudyHorizontalAnchor, StudyInputSeries, StudyLabelObject, StudyLabelStyle,
    StudyLevelSpec, StudyLineExtend, StudyLineFillObject, StudyLineObject, StudyLineStyle,
    StudyMtfConfirmation, StudyMtfGapPolicy, StudyOpenInterestSample, StudyOutputPresentation,
    StudyPoint, StudyPolylineObject, StudyRequestContext, StudySceneObject, StudySceneObjectId,
    StudySceneState, StudySession, StudySettingValue, StudySource, StudyTableCell,
    StudyTableObject, StudyTablePosition, StudyTextAlign, StudyTextOverflow, StudyTextSize,
    StudyTextVAlign, StudyThemePalette, StudyUpdateCadence, StudyUpdateReason,
    StudyVenueLiquidations, StudyViewportGeometry, align_higher_timeframe_bar, fixed_point_to_f64,
    intrabar_range,
};
use chrono::{Datelike, TimeZone, Timelike, Utc};
use chrono_tz::Tz;
use std::collections::BTreeMap;
use std::error::Error;
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::Instant;
use wasmi::{Config, Engine, Linker, Module, Store, StoreLimits, StoreLimitsBuilder, TrapCode};

/// Required guest export returning the supported sandbox ABI version (`u32`).
pub const WASM_EXPORT_ABI_VERSION: &str = "aeris_study_abi_version";
/// Required guest export allocating `byte_len` bytes in guest linear memory (`u32 -> u32`).
pub const WASM_EXPORT_ALLOC: &str = "aeris_study_alloc";
/// Required guest export computing one output series over columnized OHLCV `f64` bars:
/// `(bars_ptr: u32, bar_count: u32, out_ptr: u32) -> i32`.
pub const WASM_EXPORT_CALCULATE: &str = "aeris_study_calculate";
/// Optional guest export computing `output_count` contiguous output series over columnized
/// OHLCV `f64` bars: `(bars_ptr: u32, bar_count: u32, out_ptr: u32, output_count: u32) -> i32`.
pub const WASM_EXPORT_CALCULATE_MULTI: &str = "aeris_study_calculate_multi";
/// Optional guest export setting one numeric input parameter `(index: u32, value: f64)` before
/// calculation.
pub const WASM_EXPORT_SET_PARAM: &str = "aeris_study_set_param";
/// Optional guest export setting one parameter identifier `(index: u32, ptr: u32, len: u32)`.
pub const WASM_EXPORT_SET_PARAM_NAME: &str = "aeris_study_set_param_name";
/// Optional guest export setting one UTF-8 string input parameter `(index: u32, ptr: u32, len: u32)`.
pub const WASM_EXPORT_SET_STR_PARAM: &str = "aeris_study_set_str_param";
/// Optional guest export setting the chart's visible bar index range `(left: u32, right: u32)`.
pub const WASM_EXPORT_SET_VIEWPORT: &str = "aeris_study_set_viewport";
/// Optional guest export receiving the bar timestamps slice `(ptr: u32, count: u32)` where
/// `ptr` points to `count` little-endian `i64` Unix-nanosecond timestamps.
pub const WASM_EXPORT_SET_TIMESTAMPS: &str = "aeris_study_set_timestamps";
/// Optional guest export receiving instrument & execution metadata:
/// `(timeframe_secs: u32, price_scale: u32, qty_scale: u32, flags: u32, symbol_ptr: u32, symbol_len: u32)`.
pub const WASM_EXPORT_SET_META: &str = "aeris_study_set_meta";
/// Optional guest export receiving extended authoritative instrument metadata:
/// `(mintick: f64, point_value: f64, lot_size: f64, str_ptr: u32, str_len: u32)`.
pub const WASM_EXPORT_SET_SYMINFO_EXT: &str = "aeris_study_set_syminfo_ext";
/// Optional guest export receiving host-computed IANA civil calendar fields and session bitmasks:
/// `(civil_ptr: u32, session_mask_ptr: u32, bar_count: u32)`.
pub const WASM_EXPORT_SET_TIME_CONTEXT: &str = "aeris_study_set_time_context";
/// Optional guest export receiving one aligned secondary (MTF or multi-symbol) OHLCV series:
/// `(slot: u32, ptr: u32, bar_count: u32)` where `ptr` points to 5 contiguous `f64` columns.
pub const WASM_EXPORT_SET_SECONDARY: &str = "aeris_study_set_secondary";
/// Optional guest export receiving unexpanded native secondary bars + alignment index map:
/// `(slot: u32, bars_ptr: u32, sec_len: u32, ts_ptr: u32, align_ptr: u32, prim_len: u32)`.
pub const WASM_EXPORT_SET_SECONDARY_RAW: &str = "aeris_study_set_secondary_raw";
/// Optional guest export receiving lower-timeframe intrabar sub-slices per primary bar:
/// `(slot: u32, bars_ptr: u32, ltf_len: u32, spans_ptr: u32, prim_len: u32)`.
pub const WASM_EXPORT_SET_LTF_SERIES: &str = "aeris_study_set_ltf_series";
/// Optional guest export receiving resolved study-on-study `input.source` values:
/// `(param_index: u32, ptr: u32, bar_count: u32)`.
pub const WASM_EXPORT_SET_SOURCE_SERIES: &str = "aeris_study_set_source_series";
/// Optional guest export receiving per-bar order-flow columns (`buy_vol`, `sell_vol`, `delta`,
/// `trade_count`, `poc`): `(ptr: u32, bar_count: u32)`.
pub const WASM_EXPORT_SET_ORDER_FLOW: &str = "aeris_study_set_order_flow";
/// Optional guest export receiving extended per-bar order-flow columns (`min_delta`, `max_delta`,
/// `vah`, `val`, `buy_imbalances`, `sell_imbalances`): `(ptr: u32, bar_count: u32)`.
pub const WASM_EXPORT_SET_ORDER_FLOW_EXT: &str = "aeris_study_set_order_flow_ext";
/// Optional guest export receiving live BBO quote + up to 32 L2 depth levels:
/// `(bid_px: f64, bid_qty: f64, ask_px: f64, ask_qty: f64, levels_ptr: u32, level_count: u32)`.
pub const WASM_EXPORT_SET_BOOK_SNAPSHOT: &str = "aeris_study_set_book_snapshot";
/// Optional guest export receiving recent live trade prints (newest first, packed 4 `f64`s per
/// trade: `time_ms`, `price`, `qty`, `side` where `+1.0` = Buy, `-1.0` = Sell, `0.0` = Unknown):
/// `(ptr: u32, trade_count: u32)`.
pub const WASM_EXPORT_SET_RECENT_TRADES: &str = "aeris_study_set_recent_trades";
/// Optional guest export receiving price-level aggregated volume across the entire retained live
/// trade window (up to 65,536 trades), packed 4 `f64`s per level (`price`, `buy_vol`, `sell_vol`,
/// `trade_count`) sorted ascending by price: `(ptr: u32, level_count: u32)`.
pub const WASM_EXPORT_SET_TAPE_PROFILE: &str = "aeris_study_set_tape_profile";
/// Optional guest export receiving aligned per-bar Open Interest (`open`, `high`, `low`, `close`):
/// `(ptr: u32, bar_count: u32)`.
pub const WASM_EXPORT_SET_OPEN_INTEREST: &str = "aeris_study_set_open_interest";
/// Optional guest export receiving one venue's aligned per-bar liquidation columns
/// (`long_usd`, `short_usd`, `long_contracts`, `short_contracts`):
/// `(slot: u32, name_ptr: u32, name_len: u32, data_ptr: u32, bar_count: u32)`.
pub const WASM_EXPORT_SET_LIQUIDATIONS: &str = "aeris_study_set_liquidations";
/// Maximum constituent liquidation venues passed across the WASM boundary.
pub const MAX_WASM_LIQUIDATION_VENUES: usize = 8;
/// Optional guest export returning the linear-memory pointer of the encoded scene command buffer.
pub const WASM_EXPORT_SCENE_PTR: &str = "aeris_study_scene_ptr";
/// Optional guest export returning the byte length of the encoded scene command buffer.
pub const WASM_EXPORT_SCENE_LEN: &str = "aeris_study_scene_len";
/// Optional guest export computing one incremental bar step inside a persistent bounded store:
/// `(bar_index: u32, flags: u32, open: f64, high: f64, low: f64, close: f64, volume: f64, timestamp_ns: i64, out_ptr: u32, output_count: u32) -> i32`.
pub const WASM_EXPORT_ON_BAR: &str = "aeris_study_on_bar";
/// Optional guest export resetting temporary host-transfer scratch arena at wave start (`() -> ()`).
pub const WASM_EXPORT_BEGIN_WAVE: &str = "aeris_study_begin_wave";
/// Optional guest export allocating `byte_len` bytes from the reusable wave scratch arena (`u32 -> u32`).
pub const WASM_EXPORT_ALLOC_SCRATCH: &str = "aeris_study_alloc_scratch";
/// Optional guest export receiving wave execution context `(update_reason: u32, dirty_from: u32)`.
pub const WASM_EXPORT_SET_EXEC_CONTEXT: &str = "aeris_study_set_exec_context";
/// Optional guest export receiving active chart theme palette
/// `(is_dark, bg, surface, fg, muted_fg, grid, bull, bear, accent)`.
pub const WASM_EXPORT_SET_THEME: &str = "aeris_study_set_theme";
/// Optional guest export receiving pane pixel geometry and Y-axis transform params
/// `(pane_w, pane_h, dpr, price_min, price_max, is_log, bar_spacing, log_logical_offset, log_coord_offset)`.
pub const WASM_EXPORT_SET_VIEWPORT_GEOMETRY: &str = "aeris_study_set_viewport_geometry";
/// Optional guest export receiving packed structure-of-arrays historical price-level footprint buffers:
/// `(offsets_ptr, has_data_ptr, steps_ptr, prices_ptr, buy_vols_ptr, sell_vols_ptr, bar_count, total_levels)`.
pub const WASM_EXPORT_SET_FOOTPRINT: &str = "aeris_study_set_footprint";
/// Required guest linear memory export name.
pub const WASM_EXPORT_MEMORY: &str = "memory";

/// Maximum encoded scene command buffer size read from one sandbox execution (2 MiB).
const MAX_WASM_SCENE_BYTES: usize = 2 * 1024 * 1024;
/// Maximum runtime log entries decoded from one sandbox execution wave.
pub const MAX_WASM_LOGS_PER_WAVE: usize = 32;
/// Maximum UTF-8 bytes retained per runtime log entry.
pub const MAX_WASM_LOG_MESSAGE_BYTES: usize = 256;
/// Maximum UTF-8 bytes passed for the instrument symbol metadata.
const MAX_WASM_SYMBOL_BYTES: usize = 64;

const OP_BOX: u8 = 1;
const OP_LINE: u8 = 2;
const OP_POLYLINE: u8 = 3;
const OP_LABEL: u8 = 4;
const OP_TABLE_CELL: u8 = 5;
const OP_BAR_COLOR: u8 = 6;
const OP_BG_COLOR: u8 = 7;
const OP_ALERT: u8 = 8;
const OP_LOG: u8 = 9;
const OP_BOX_EX: u8 = 10;
const OP_LINE_FILL: u8 = 11;
const OP_PLOT_COLOR: u8 = 12;
const OP_PLOT_SHAPE: u8 = 13;
const OP_STRATEGY_ENTRY: u8 = 14;
const OP_STRATEGY_EXIT: u8 = 15;
const OP_STRATEGY_CLOSE: u8 = 16;
const OP_STRATEGY_CLOSE_ALL: u8 = 17;
const OP_BOX_V2: u8 = 18;
const OP_LABEL_V2: u8 = 19;
const OP_PLOT_SHAPE_V2: u8 = 20;
const OP_TABLE_CELL_V2: u8 = 21;
const OP_FILL_COLOR: u8 = 22;
const OP_PLOT_CANDLE: u8 = 23;
const OP_KEYED_PREFIX: u8 = 24;
const OP_DELETE_KEYED: u8 = 25;
const OP_STRATEGY_ENTRY_EX: u8 = 26;
const OP_STRATEGY_EXIT_TRAILING: u8 = 27;
const OP_STRATEGY_CANCEL: u8 = 28;
const OP_STRATEGY_CANCEL_ALL: u8 = 29;
const OP_ANCHOR_PREFIX: u8 = 30;
const OP_BOX_TEXT_CTRL_PREFIX: u8 = 31;
const OP_POLYLINE_FILL_PREFIX: u8 = 32;
const OP_CIRCLE_V1: u8 = 33;

/// Maximum numeric/string input parameters passed across the WASM boundary.
const MAX_WASM_PARAMS: usize = 32;
/// Maximum UTF-8 bytes passed for a single string parameter.
const MAX_WASM_STR_PARAM_BYTES: usize = 256;
/// Maximum aligned secondary (MTF / multi-symbol) series passed to one WASM study.
pub const MAX_WASM_SECONDARY_SERIES: usize = 8;
/// Maximum lower-timeframe intrabar series passed to one WASM study.
pub const MAX_WASM_LTF_SERIES: usize = 2;
/// Maximum named session bitmasks precomputed per bar by the host.
pub const MAX_WASM_SESSIONS: usize = 8;
/// Maximum order-book depth levels passed per side across the WASM boundary.
pub const MAX_WASM_BOOK_LEVELS: usize = 32;
/// Maximum recent live trade prints passed across the WASM boundary (newest first).
pub const MAX_WASM_RECENT_TRADES: usize = 2_048;
/// Maximum price-aggregated live tape levels passed across the WASM boundary.
pub const MAX_WASM_TAPE_LEVELS: usize = 512;

const META_FLAG_REALTIME: u32 = 1 << 0;
const META_FLAG_CONFIRMED_BAR: u32 = 1 << 1;
const META_FLAG_NEW_BAR: u32 = 1 << 2;

/// Number of `f64` columns packed into the input buffer (`open`, `high`, `low`, `close`, `volume`).
const INPUT_COLUMN_COUNT: usize = 5;

/// Structured failure returned when compiling, validating, or executing a sandboxed `.wasm` study.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WasmSandboxError {
    EmptyArtifact,
    ArtifactTooLarge { maximum: usize, actual: usize },
    CompileFailed(String),
    ImportDenied { module: String, name: String },
    InstantiationFailed(String),
    MissingExport(&'static str),
    AbiVersionMismatch { expected: u32, actual: u32 },
    InconsistentInputBars,
    InputTooLarge { maximum: usize, actual: usize },
    AllocationFailed { requested_bytes: usize },
    MemoryAccessOutOfBounds,
    FuelExhausted,
    MemoryLimitExceeded,
    GuestTrap(String),
    GuestError(i32),
    InvalidOutputValue { index: usize },
}

impl fmt::Display for WasmSandboxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyArtifact => write!(f, "sandbox wasm artifact is empty"),
            Self::ArtifactTooLarge { maximum, actual } => {
                write!(
                    f,
                    "sandbox wasm artifact size {actual} exceeds {maximum} bytes"
                )
            }
            Self::CompileFailed(msg) => write!(f, "sandbox wasm compilation failed: {msg}"),
            Self::ImportDenied { module, name } => {
                write!(
                    f,
                    "sandbox wasm module imports disallowed host symbol {module}.{name}"
                )
            }
            Self::InstantiationFailed(msg) => {
                write!(f, "sandbox wasm instantiation failed: {msg}")
            }
            Self::MissingExport(name) => {
                write!(f, "sandbox wasm module is missing required export '{name}'")
            }
            Self::AbiVersionMismatch { expected, actual } => {
                write!(
                    f,
                    "sandbox wasm ABI version {actual} does not match host ABI version {expected}"
                )
            }
            Self::InconsistentInputBars => {
                write!(
                    f,
                    "columnar bar input lengths or timestamps are inconsistent"
                )
            }
            Self::InputTooLarge { maximum, actual } => {
                write!(
                    f,
                    "input bar count {actual} exceeds sandbox limit {maximum}"
                )
            }
            Self::AllocationFailed { requested_bytes } => {
                write!(
                    f,
                    "guest allocator failed to allocate {requested_bytes} bytes"
                )
            }
            Self::MemoryAccessOutOfBounds => {
                write!(f, "guest memory pointer is out of linear memory bounds")
            }
            Self::FuelExhausted => {
                write!(f, "sandboxed study exceeded its instruction fuel limit")
            }
            Self::MemoryLimitExceeded => {
                write!(f, "sandboxed study exceeded its linear memory limit")
            }
            Self::GuestTrap(msg) => write!(f, "sandboxed study trapped: {msg}"),
            Self::GuestError(code) => write!(f, "sandboxed study returned error code {code}"),
            Self::InvalidOutputValue { index } => {
                write!(
                    f,
                    "sandboxed study produced a non-finite infinite output at bar index {index}"
                )
            }
        }
    }
}

impl Error for WasmSandboxError {}

/// Execution telemetry returned alongside computed study points.
#[derive(Clone, Debug, PartialEq)]
pub struct WasmExecutionResult {
    /// Computed study output values aligned 1:1 with the input bars (`None` = hard gap).
    pub values: Vec<Option<f64>>,
    /// Exact instruction fuel consumed by this execution wave.
    pub fuel_consumed: u64,
}

/// Severity level for a runtime debug log emitted by a sandboxed WASM study.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WasmStudyLogLevel {
    Info,
    Warn,
    Error,
}

/// One bounded debug log entry emitted by a sandboxed WASM study during execution.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WasmStudyLogEntry {
    pub level: WasmStudyLogLevel,
    pub message: String,
}

/// Alignment policy for one secondary (MTF or multi-symbol) market dependency of a WASM study.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct WasmSecondaryRequestSpec {
    pub confirmation: StudyMtfConfirmation,
    pub gaps: StudyMtfGapPolicy,
}

/// Primary-aligned secondary OHLCV columns (`f64::NAN` where unaligned/gapped) passed into WASM.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WasmAlignedSecondary {
    pub open: Vec<f64>,
    pub high: Vec<f64>,
    pub low: Vec<f64>,
    pub close: Vec<f64>,
    pub volume: Vec<f64>,
}

/// Per-bar order-flow columns (`buy_vol`, `sell_vol`, `delta`, `trade_count`, `poc`, plus
/// extended `min_delta`, `max_delta`, `vah`, `val`, `buy_imbalances`, `sell_imbalances`) passed into WASM.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WasmOrderFlowColumns {
    pub buy_vol: Vec<f64>,
    pub sell_vol: Vec<f64>,
    pub delta: Vec<f64>,
    pub trade_count: Vec<f64>,
    pub poc: Vec<f64>,
    pub min_delta: Vec<f64>,
    pub max_delta: Vec<f64>,
    pub vah: Vec<f64>,
    pub val: Vec<f64>,
    pub buy_imbalances: Vec<f64>,
    pub sell_imbalances: Vec<f64>,
}

/// Unexpanded native secondary OHLCV bars plus primary-to-secondary alignment map (`-1` = unaligned).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WasmRawSecondarySeries {
    pub timestamps_unix_nanos: Vec<i64>,
    pub open: Vec<f64>,
    pub high: Vec<f64>,
    pub low: Vec<f64>,
    pub close: Vec<f64>,
    pub volume: Vec<f64>,
    pub primary_to_secondary: Vec<i32>,
}

/// Lower-timeframe intrabar OHLCV columns plus `(start_index, len)` span per primary bar.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WasmIntrabarSeries {
    pub open: Vec<f64>,
    pub high: Vec<f64>,
    pub low: Vec<f64>,
    pub close: Vec<f64>,
    pub volume: Vec<f64>,
    pub spans: Vec<(u32, u32)>,
}

/// Live BBO quote and up to 32 L2 depth levels per side passed into WASM.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WasmBookSnapshot {
    pub bid_price: f64,
    pub bid_qty: f64,
    pub ask_price: f64,
    pub ask_qty: f64,
    pub bids: Vec<(f64, f64)>,
    pub asks: Vec<(f64, f64)>,
}

/// Primary-aligned per-bar Open Interest OHLC columns passed into WASM.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WasmOpenInterestColumns {
    pub open: Vec<f64>,
    pub high: Vec<f64>,
    pub low: Vec<f64>,
    pub close: Vec<f64>,
}

/// Authoritative instrument specification metadata passed into WASM (`syminfo.*`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WasmExtendedSyminfo {
    pub mintick: f64,
    pub point_value: f64,
    pub lot_size: f64,
    pub provider_id: String,
    pub venue: String,
    pub display_symbol: String,
    pub currency: String,
    pub asset_class: String,
    pub contract_expiry: String,
    pub timezone: String,
}

/// Optional rich market, calendar, and microstructure context passed into a WASM execution wave.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WasmExecutionExtras {
    pub param_names: Vec<String>,
    pub raw_secondaries: Vec<WasmRawSecondarySeries>,
    pub intrabar_series: Vec<WasmIntrabarSeries>,
    pub source_series: Vec<(usize, Vec<f64>)>,
    pub syminfo_ext: Option<WasmExtendedSyminfo>,
    pub sessions: Vec<StudySession>,
    pub book_snapshot: Option<WasmBookSnapshot>,
    /// Recent live trade prints packed newest-first (`[time_ms, price, qty, side]`, stride 4).
    pub recent_trades: Option<Vec<f64>>,
    /// Full-window live tape volume aggregated by price level (`[price, buy_vol, sell_vol, count]`, stride 4).
    pub tape_profile: Option<Vec<f64>>,
    pub open_interest: Option<WasmOpenInterestColumns>,
    pub strategy_config: Option<crate::strategy::StrategyConfig>,
    pub theme: Option<StudyThemePalette>,
    pub viewport_geometry: Option<StudyViewportGeometry>,
    pub footprint: Option<WasmFootprintSoa>,
}

/// Flat packed Structure-of-Arrays price-level footprint buffers aligned per bar (`bar_offsets.len() == bar_count + 1`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WasmFootprintSoa {
    pub bar_offsets: Vec<u32>,
    pub has_data: Vec<u8>,
    pub level_steps: Vec<f64>,
    pub prices: Vec<f64>,
    pub buy_vols: Vec<f64>,
    pub sell_vols: Vec<f64>,
}

/// Complete host runtime bridge configuration for wrapping a [`CompiledWasmStudy`] into a
/// [`NativeStudyProgram`].
#[derive(Clone)]
#[allow(clippy::struct_excessive_bools)]
pub struct WasmStudyRuntimeSpec {
    pub output_count: usize,
    pub param_identifiers: Vec<String>,
    pub secondary_specs: Vec<WasmSecondaryRequestSpec>,
    pub ltf_count: usize,
    /// `(param_index, dependency_input_index)` pairs for study-on-study `input.source` chaining.
    pub source_dep_indices: Vec<(usize, usize)>,
    pub sessions: Vec<StudySession>,
    pub timezone_override: Option<String>,
    pub include_order_flow: bool,
    pub include_footprint: bool,
    pub include_quotes_depth: bool,
    pub include_open_interest: bool,
    pub include_liquidations: bool,
    pub uses_viewport: bool,
    pub program_digest: Option<[u8; 32]>,
    pub update_cadence: StudyUpdateCadence,
    pub optional_secondary_inputs: bool,
    pub fills: Vec<(StudyFillSpec, Option<StudyColor>)>,
    pub levels: Vec<StudyLevelSpec>,
    pub output_presentations: Vec<(usize, StudyOutputPresentation)>,
    pub strategy_config: crate::strategy::StrategyConfig,
    pub limits: StudySandboxLimits,
    pub telemetry_sink: Option<WasmStudyTelemetrySink>,
}

impl Default for WasmStudyRuntimeSpec {
    fn default() -> Self {
        Self {
            output_count: 1,
            param_identifiers: Vec::new(),
            secondary_specs: Vec::new(),
            ltf_count: 0,
            source_dep_indices: Vec::new(),
            sessions: Vec::new(),
            timezone_override: None,
            include_order_flow: false,
            include_footprint: false,
            include_quotes_depth: false,
            include_open_interest: false,
            include_liquidations: false,
            uses_viewport: false,
            program_digest: None,
            update_cadence: StudyUpdateCadence::EveryTick,
            optional_secondary_inputs: true,
            fills: Vec::new(),
            levels: Vec::new(),
            output_presentations: Vec::new(),
            strategy_config: crate::strategy::StrategyConfig::default(),
            limits: StudySandboxLimits::default(),
            telemetry_sink: None,
        }
    }
}

/// Primary-aligned per-venue liquidation columns (`long_usd`, `short_usd`, `long_contracts`,
/// `short_contracts`) passed into WASM.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WasmVenueLiquidationColumns {
    pub venue_id: String,
    pub long_usd: Vec<f64>,
    pub short_usd: Vec<f64>,
    pub long_contracts: Vec<f64>,
    pub short_contracts: Vec<f64>,
}

/// Read-only instrument and execution metadata passed into a sandboxed WASM study.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct WasmStudyMeta {
    pub timeframe_seconds: u32,
    pub price_scale: u8,
    pub quantity_scale: u8,
    pub is_realtime: bool,
    pub is_confirmed_bar: bool,
    pub is_new_bar: bool,
    pub symbol: String,
    pub update_reason: StudyUpdateReason,
    pub dirty_from: usize,
}

/// Bounded execution telemetry captured from the most recent sandboxed WASM study wave.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WasmStudyTelemetry {
    pub fuel_consumed: u64,
    pub fuel_limit: u64,
    pub elapsed_micros: u64,
    pub bar_count: usize,
    pub scene_object_count: usize,
    pub alert_count: usize,
    pub logs: Vec<WasmStudyLogEntry>,
    pub strategy_report: Option<crate::strategy::StrategyReport>,
}

/// Shared bounded sink for reading the latest execution telemetry of one live WASM study.
pub type WasmStudyTelemetrySink = Arc<Mutex<Option<WasmStudyTelemetry>>>;

/// Execution telemetry returned alongside multi-output computed study series.
#[derive(Clone, Debug, PartialEq)]
pub struct WasmMultiExecutionResult {
    /// One output vector per declared output series, each aligned 1:1 with the input bars.
    pub outputs: Vec<Vec<Option<f64>>>,
    /// Optional binary scene command buffer emitted by the guest study (boxes, lines, polylines,
    /// labels, tables, per-bar colors, background colors, alerts, logs, strategy commands).
    pub scene_bytes: Vec<u8>,
    /// Exact instruction fuel consumed by this execution wave.
    pub fuel_consumed: u64,
    /// Wall-clock duration of this execution wave in microseconds.
    pub elapsed_micros: u64,
    /// Decoded semantic alert events emitted during this wave (bounded).
    pub alerts: Vec<StudyAlertEvent>,
    /// Decoded runtime debug log entries emitted during this wave (bounded).
    pub logs: Vec<WasmStudyLogEntry>,
    /// Count of decoded scene objects in this wave.
    pub scene_object_count: usize,
    /// Strategy backtest report populated whenever the study emits strategy commands.
    pub strategy_report: Option<crate::strategy::StrategyReport>,
}

struct SandboxStoreState {
    limits: StoreLimits,
}

/// Persistent, bounded WebAssembly instance for O(dirty) incremental `aeris_study_on_bar` execution.
///
/// Reuses one `wasmi::Store` and one fixed 32-`f64` output scratch slot across live ticks while
/// strictly resetting per-step instruction fuel and enforcing linear memory ceilings.
type OnBarTypedFunc = wasmi::TypedFunc<(u32, u32, f64, f64, f64, f64, f64, i64, u32, u32), i32>;

pub struct WasmIncrementalInstance {
    store: Store<SandboxStoreState>,
    instance: wasmi::Instance,
    memory: wasmi::Memory,
    on_bar_fn: OnBarTypedFunc,
    out_ptr: u32,
    limits: StudySandboxLimits,
    last_bar_count: usize,
    transaction_generation: u64,
}

#[derive(Clone, Default)]
struct WasmHostTransactionState {
    generation: u64,
    last_bar_count: usize,
    memory_total_bytes: usize,
    /// Trailing-zero-trimmed snapshot of WASM linear memory at the committed transaction boundary.
    memory_prefix: Vec<u8>,
    keyed_scene_ids: BTreeMap<u64, StudySceneObjectId>,
    last_liq_bucket_total: usize,
    last_oi_bucket_total: usize,
}

fn wasm_host_state_runtime_bytes(state: &WasmHostTransactionState) -> usize {
    size_of::<WasmHostTransactionState>()
        .saturating_add(state.memory_prefix.capacity())
        .saturating_add(
            state
                .keyed_scene_ids
                .len()
                .saturating_mul(size_of::<(u64, StudySceneObjectId)>() * 2),
        )
}

fn wasm_host_state_clone(state: &WasmHostTransactionState) -> WasmHostTransactionState {
    state.clone()
}

// Signature is fixed by `aeris_market_runtime::study::NativeStudyStateFactory`; this factory
// never fails but must still return `Result` to match that function-pointer type.
#[allow(clippy::unnecessary_wraps)]
fn wasm_host_state_factory(
    _settings: &crate::StudySettings,
) -> Result<aeris_market_runtime::study::NativeStudyState, String> {
    Ok(
        aeris_market_runtime::study::NativeStudyState::new_transactional(
            WasmHostTransactionState::default(),
            wasm_host_state_runtime_bytes,
            wasm_host_state_clone,
        ),
    )
}

impl WasmIncrementalInstance {
    /// Steps one bar incrementally inside the persistent sandboxed store, returning `output_count`
    /// values and the exact instruction fuel consumed by this single bar step.
    ///
    /// # Errors
    /// Returns [`WasmSandboxError`] on fuel exhaustion, trap, guest error, or invalid output.
    #[allow(clippy::too_many_arguments)]
    pub fn step_bar(
        &mut self,
        bar_index: usize,
        is_new_bar: bool,
        is_confirmed: bool,
        open: f64,
        high: f64,
        low: f64,
        close: f64,
        volume: f64,
        timestamp_ns: i64,
        output_count: usize,
    ) -> Result<(Vec<Option<f64>>, u64), WasmSandboxError> {
        let count = output_count.clamp(1, 32);
        let initial_fuel = self.limits.max_instruction_fuel;
        self.store
            .set_fuel(initial_fuel)
            .map_err(|err| WasmSandboxError::InstantiationFailed(err.to_string()))?;
        let out_byte_len = count * size_of::<f64>();
        let nan_fill: Vec<u8> = f64::NAN
            .to_le_bytes()
            .into_iter()
            .cycle()
            .take(out_byte_len)
            .collect();
        self.memory
            .write(&mut self.store, self.out_ptr as usize, &nan_fill)
            .map_err(|_| WasmSandboxError::MemoryAccessOutOfBounds)?;
        let mut flags = 0_u32;
        if is_new_bar {
            flags |= 1;
        }
        if is_confirmed {
            flags |= 2;
        }
        let bar_u32 = u32::try_from(bar_index).unwrap_or(0);
        let count_u32 = u32::try_from(count).unwrap_or(1);
        let status = self
            .on_bar_fn
            .call(
                &mut self.store,
                (
                    bar_u32,
                    flags,
                    open,
                    high,
                    low,
                    close,
                    volume,
                    timestamp_ns,
                    self.out_ptr,
                    count_u32,
                ),
            )
            .map_err(|err| classify_wasmi_error(&err, false))?;
        if status != 0 {
            return Err(WasmSandboxError::GuestError(status));
        }
        let mut raw = vec![0_u8; out_byte_len];
        self.memory
            .read(&self.store, self.out_ptr as usize, &mut raw)
            .map_err(|_| WasmSandboxError::MemoryAccessOutOfBounds)?;
        let values = decode_output_f64_values(&raw, count)?;
        let remaining = self.store.get_fuel().unwrap_or(0);
        let fuel_consumed = initial_fuel.saturating_sub(remaining);
        Ok((values, fuel_consumed))
    }

    /// Reads the scene command buffer emitted during the most recent `step_bar` wave.
    ///
    /// # Errors
    /// Returns [`WasmSandboxError`] on trap or out-of-bounds memory read.
    pub fn read_scene_bytes(&mut self) -> Result<Vec<u8>, WasmSandboxError> {
        read_wasm_scene_buffer(self.instance, &mut self.store, self.memory)
    }

    fn snapshot_memory_trimmed(&self) -> (usize, Vec<u8>) {
        snapshot_memory_trimmed(self.memory, &self.store)
    }

    fn restore_memory_trimmed(
        &mut self,
        total_bytes: usize,
        prefix: &[u8],
    ) -> Result<(), WasmSandboxError> {
        restore_memory_trimmed(self.memory, &mut self.store, total_bytes, prefix)
    }
}

fn wasm_bytes_fingerprint(bytes: &[u8]) -> [u8; 32] {
    use std::hash::{Hash, Hasher};

    let mut out = [0_u8; 32];
    let (slots, _) = out.as_chunks_mut::<8>();
    for (chunk_idx, slot) in slots.iter_mut().enumerate() {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (chunk_idx as u64).hash(&mut h);
        bytes.len().hash(&mut h);
        bytes.hash(&mut h);
        *slot = h.finish().to_le_bytes();
    }
    out
}

fn snapshot_memory_trimmed(
    memory: wasmi::Memory,
    store: &Store<SandboxStoreState>,
) -> (usize, Vec<u8>) {
    let data = memory.data(store);
    let total = data.len();
    let used = data.iter().rposition(|&b| b != 0).map_or(0, |idx| idx + 1);
    (total, data[..used].to_vec())
}

fn restore_memory_trimmed(
    memory: wasmi::Memory,
    store: &mut Store<SandboxStoreState>,
    total_bytes: usize,
    prefix: &[u8],
) -> Result<(), WasmSandboxError> {
    let current_bytes = memory.data_size(&*store);
    if total_bytes > current_bytes {
        let page_bytes = 65_536_usize;
        let extra_pages = (total_bytes - current_bytes).div_ceil(page_bytes);
        memory
            .grow(&mut *store, extra_pages as u64)
            .map_err(|_| WasmSandboxError::MemoryAccessOutOfBounds)?;
    }
    let data = memory.data_mut(store);
    if prefix.len() > data.len() {
        return Err(WasmSandboxError::MemoryAccessOutOfBounds);
    }
    data[..prefix.len()].copy_from_slice(prefix);
    data[prefix.len()..].fill(0);
    Ok(())
}

/// Persistent sandboxed WebAssembly instance for `run(ctx)` indicators (`aeris_study_calculate*`),
/// keeping guest linear memory (`ctx.state::<T>()`) alive across ticks/pans while resetting only
/// host-transfer scratch allocations at the start of each wave.
pub struct WasmRunInstance {
    store: Store<SandboxStoreState>,
    instance: wasmi::Instance,
    memory: wasmi::Memory,
    alloc_fn: wasmi::TypedFunc<u32, u32>,
    alloc_scratch_fn: Option<wasmi::TypedFunc<u32, u32>>,
    begin_wave_fn: Option<wasmi::TypedFunc<(), ()>>,
    single_fn: wasmi::TypedFunc<(u32, u32, u32), i32>,
    multi_fn: Option<wasmi::TypedFunc<(u32, u32, u32, u32), i32>>,
    limits: StudySandboxLimits,
    transaction_generation: u64,
}

#[derive(Clone, Default)]
struct WasmRunTransactionState {
    generation: u64,
    series_key: Option<BarSeriesKey>,
    memory_total_bytes: usize,
    memory_prefix: Vec<u8>,
    footprint_cache: FootprintCache,
}

/// Live footprint levels per bar open: the price step they were binned at and each level's
/// `(price, buy quantity, sell quantity)`, bounded to the newest bars.
type FootprintCache = BTreeMap<i64, (f64, Vec<(i64, i64, i64)>)>;

fn wasm_run_state_runtime_bytes(state: &WasmRunTransactionState) -> usize {
    let fp_bytes = state
        .footprint_cache
        .values()
        .map(|(_, levels)| {
            size_of::<i64>() + size_of::<f64>() + levels.capacity() * size_of::<(i64, i64, i64)>()
        })
        .sum::<usize>();
    size_of::<WasmRunTransactionState>()
        .saturating_add(state.memory_prefix.capacity())
        .saturating_add(fp_bytes)
}

fn wasm_run_state_clone(state: &WasmRunTransactionState) -> WasmRunTransactionState {
    state.clone()
}

#[allow(clippy::unnecessary_wraps)]
fn wasm_run_state_factory(
    _settings: &crate::StudySettings,
) -> Result<aeris_market_runtime::study::NativeStudyState, String> {
    Ok(
        aeris_market_runtime::study::NativeStudyState::new_transactional(
            WasmRunTransactionState::default(),
            wasm_run_state_runtime_bytes,
            wasm_run_state_clone,
        ),
    )
}

/// Pre-compiled, zero-authority WebAssembly study module validated against
/// `STUDY_SANDBOX_ABI_VERSION = 1`.
#[derive(Clone)]
pub struct CompiledWasmStudy {
    engine: Engine,
    module: Arc<Module>,
    program_digest: [u8; 32],
}

impl fmt::Debug for CompiledWasmStudy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CompiledWasmStudy").finish_non_exhaustive()
    }
}

impl CompiledWasmStudy {
    /// Compiles and validates raw `.wasm` bytes against the zero-authority sandbox policy
    /// and probes `aeris_study_abi_version()` under bounded fuel and memory limits.
    ///
    /// # Errors
    /// Returns [`WasmSandboxError`] if the artifact is empty/oversized, fails validation,
    /// declares any host import, misses required exports, or mismatches `STUDY_SANDBOX_ABI_VERSION`.
    pub fn from_bytes(
        wasm_bytes: &[u8],
        limits: StudySandboxLimits,
    ) -> Result<Self, WasmSandboxError> {
        if wasm_bytes.is_empty() {
            return Err(WasmSandboxError::EmptyArtifact);
        }
        if wasm_bytes.len() > MAXIMUM_SANDBOX_ARTIFACT_BYTES {
            return Err(WasmSandboxError::ArtifactTooLarge {
                maximum: MAXIMUM_SANDBOX_ARTIFACT_BYTES,
                actual: wasm_bytes.len(),
            });
        }

        let mut config = Config::default();
        config.consume_fuel(true);
        let engine = Engine::new(&config);
        let module = Module::new(&engine, wasm_bytes)
            .map_err(|err| WasmSandboxError::CompileFailed(err.to_string()))?;

        // Enforce zero ambient authority: no host imports are permitted.
        if let Some(import) = module.imports().next() {
            return Err(WasmSandboxError::ImportDenied {
                module: import.module().to_string(),
                name: import.name().to_string(),
            });
        }

        let compiled = Self {
            engine,
            module: Arc::new(module),
            program_digest: wasm_bytes_fingerprint(wasm_bytes),
        };
        compiled.verify_abi_and_exports(limits)?;
        Ok(compiled)
    }

    /// Deterministic content fingerprint of the compiled WebAssembly module.
    #[must_use]
    pub const fn program_digest(&self) -> [u8; 32] {
        self.program_digest
    }

    fn create_store(
        &self,
        limits: StudySandboxLimits,
    ) -> Result<Store<SandboxStoreState>, WasmSandboxError> {
        let store_limits = StoreLimitsBuilder::new()
            .memory_size(limits.max_memory_bytes)
            .tables(16)
            .instances(1)
            .memories(1)
            .build();
        let mut store = Store::new(
            &self.engine,
            SandboxStoreState {
                limits: store_limits,
            },
        );
        store.limiter(|state| &mut state.limits);
        store
            .set_fuel(limits.max_instruction_fuel)
            .map_err(|err| WasmSandboxError::InstantiationFailed(err.to_string()))?;
        Ok(store)
    }

    fn verify_abi_and_exports(&self, limits: StudySandboxLimits) -> Result<(), WasmSandboxError> {
        let mut store = self.create_store(limits)?;
        let linker = Linker::<SandboxStoreState>::new(&self.engine);
        let instance = linker
            .instantiate_and_start(&mut store, &self.module)
            .map_err(|err| classify_wasmi_error(&err, true))?;

        let _memory = instance
            .get_memory(&store, WASM_EXPORT_MEMORY)
            .ok_or(WasmSandboxError::MissingExport(WASM_EXPORT_MEMORY))?;
        let abi_fn = instance
            .get_typed_func::<(), u32>(&store, WASM_EXPORT_ABI_VERSION)
            .map_err(|_| WasmSandboxError::MissingExport(WASM_EXPORT_ABI_VERSION))?;
        let _alloc_fn = instance
            .get_typed_func::<u32, u32>(&store, WASM_EXPORT_ALLOC)
            .map_err(|_| WasmSandboxError::MissingExport(WASM_EXPORT_ALLOC))?;
        let _calc_fn = instance
            .get_typed_func::<(u32, u32, u32), i32>(&store, WASM_EXPORT_CALCULATE)
            .map_err(|_| WasmSandboxError::MissingExport(WASM_EXPORT_CALCULATE))?;

        let actual_abi = abi_fn
            .call(&mut store, ())
            .map_err(|err| classify_wasmi_error(&err, false))?;
        if actual_abi != STUDY_SANDBOX_ABI_VERSION {
            return Err(WasmSandboxError::AbiVersionMismatch {
                expected: STUDY_SANDBOX_ABI_VERSION,
                actual: actual_abi,
            });
        }
        Ok(())
    }

    /// Executes this sandboxed study over one columnized OHLCV bar batch in a fresh isolated
    /// `wasmi::Store` bounded by `limits`, returning `output_count` output series.
    ///
    /// # Errors
    /// Returns [`WasmSandboxError`] on inconsistent input, fuel exhaustion, memory ceiling
    /// violation, guest trap, guest error code, or non-finite infinite output.
    pub fn execute_columnar_outputs(
        &self,
        bars: &StudySandboxColumnarBars,
        output_count: usize,
        limits: StudySandboxLimits,
    ) -> Result<WasmMultiExecutionResult, WasmSandboxError> {
        self.execute_columnar_with_params(bars, output_count, &[], limits)
    }

    /// Executes this sandboxed study with optional numeric input parameters passed via
    /// `aeris_study_set_param` before calculation.
    ///
    /// # Errors
    /// Returns [`WasmSandboxError`] on inconsistent input, fuel exhaustion, memory ceiling
    /// violation, guest trap, guest error code, or non-finite infinite output.
    pub fn execute_columnar_with_params(
        &self,
        bars: &StudySandboxColumnarBars,
        output_count: usize,
        params: &[f64],
        limits: StudySandboxLimits,
    ) -> Result<WasmMultiExecutionResult, WasmSandboxError> {
        self.execute_columnar_full(bars, output_count, params, None, limits)
    }

    /// Returns `true` if this compiled module exports the optional O(dirty) incremental
    /// `aeris_study_on_bar` entrypoint.
    #[must_use]
    pub fn supports_incremental(&self) -> bool {
        self.module
            .exports()
            .any(|export| export.name() == WASM_EXPORT_ON_BAR)
    }

    /// Creates a persistent bounded [`WasmIncrementalInstance`] initialized with parameters and
    /// instrument metadata, ready for O(dirty) live-tick `step_bar` calls.
    ///
    /// # Errors
    /// Returns [`WasmSandboxError`] if the module does not export `aeris_study_on_bar` or fails
    /// instantiation/initialization.
    pub fn instantiate_incremental(
        &self,
        params: &[f64],
        str_params: &[(usize, String)],
        meta: &WasmStudyMeta,
        limits: StudySandboxLimits,
    ) -> Result<WasmIncrementalInstance, WasmSandboxError> {
        let mut store = self.create_store(limits)?;
        let linker = Linker::<SandboxStoreState>::new(&self.engine);
        let instance = linker
            .instantiate_and_start(&mut store, &self.module)
            .map_err(|err| classify_wasmi_error(&err, true))?;
        let memory = instance
            .get_memory(&store, WASM_EXPORT_MEMORY)
            .ok_or(WasmSandboxError::MissingExport(WASM_EXPORT_MEMORY))?;
        let alloc_fn = instance
            .get_typed_func::<u32, u32>(&store, WASM_EXPORT_ALLOC)
            .map_err(|_| WasmSandboxError::MissingExport(WASM_EXPORT_ALLOC))?;
        let on_bar_fn = instance
            .get_typed_func::<(u32, u32, f64, f64, f64, f64, f64, i64, u32, u32), i32>(
                &store,
                WASM_EXPORT_ON_BAR,
            )
            .map_err(|_| WasmSandboxError::MissingExport(WASM_EXPORT_ON_BAR))?;
        apply_wasm_params(instance, &mut store, params)?;
        apply_wasm_str_params(instance, &mut store, memory, alloc_fn, str_params)?;
        apply_wasm_meta(instance, &mut store, memory, alloc_fn, meta)?;
        let scratch_bytes = 32 * size_of::<f64>();
        let scratch_u32 =
            u32::try_from(scratch_bytes).map_err(|_| WasmSandboxError::AllocationFailed {
                requested_bytes: scratch_bytes,
            })?;
        let out_ptr = alloc_guest(&mut store, alloc_fn, scratch_u32, scratch_bytes)?;
        Ok(WasmIncrementalInstance {
            store,
            instance,
            memory,
            on_bar_fn,
            out_ptr,
            limits,
            last_bar_count: 0,
            transaction_generation: 0,
        })
    }

    /// Executes a single- or multi-output sandboxed study with optional parameter overrides and
    /// visible chart viewport range `(left_bar, right_bar)`.
    ///
    /// # Errors
    /// Returns [`WasmSandboxError`] on inconsistent input, fuel exhaustion, memory ceiling
    /// violation, guest trap, guest error code, or non-finite infinite output.
    pub fn execute_columnar_full(
        &self,
        bars: &StudySandboxColumnarBars,
        output_count: usize,
        params: &[f64],
        viewport: Option<(usize, usize)>,
        limits: StudySandboxLimits,
    ) -> Result<WasmMultiExecutionResult, WasmSandboxError> {
        let meta = WasmStudyMeta {
            timeframe_seconds: u32::try_from(
                estimate_bar_step_ns(&bars.timestamps_unix_nanos) / 1_000_000_000,
            )
            .unwrap_or(60),
            price_scale: bars.price_scale,
            quantity_scale: bars.quantity_scale,
            is_realtime: false,
            is_confirmed_bar: true,
            is_new_bar: false,
            symbol: String::new(),
            update_reason: StudyUpdateReason::Full,
            dirty_from: 0,
        };
        self.execute_columnar_with_meta(bars, output_count, params, viewport, &meta, limits)
    }

    /// Executes a single- or multi-output sandboxed study with parameters, visible chart viewport
    /// range, and full instrument/execution metadata (`timestamps_unix_nanos`, `syminfo`).
    ///
    /// # Errors
    /// Returns [`WasmSandboxError`] on inconsistent input, fuel exhaustion, memory ceiling
    /// violation, guest trap, guest error code, or non-finite infinite output.
    pub fn execute_columnar_with_meta(
        &self,
        bars: &StudySandboxColumnarBars,
        output_count: usize,
        params: &[f64],
        viewport: Option<(usize, usize)>,
        meta: &WasmStudyMeta,
        limits: StudySandboxLimits,
    ) -> Result<WasmMultiExecutionResult, WasmSandboxError> {
        self.execute_columnar_with_typed_params(
            bars,
            output_count,
            params,
            &[],
            viewport,
            meta,
            limits,
        )
    }

    /// Executes a single- or multi-output sandboxed study with numeric + UTF-8 string parameters,
    /// visible chart viewport range, and full instrument/execution metadata.
    ///
    /// # Errors
    /// Returns [`WasmSandboxError`] on inconsistent input, fuel exhaustion, memory ceiling
    /// violation, guest trap, guest error code, or non-finite infinite output.
    #[allow(clippy::too_many_arguments)]
    pub fn execute_columnar_with_typed_params(
        &self,
        bars: &StudySandboxColumnarBars,
        output_count: usize,
        params: &[f64],
        str_params: &[(usize, String)],
        viewport: Option<(usize, usize)>,
        meta: &WasmStudyMeta,
        limits: StudySandboxLimits,
    ) -> Result<WasmMultiExecutionResult, WasmSandboxError> {
        self.execute_columnar_extended(
            bars,
            output_count,
            params,
            str_params,
            &[],
            None,
            viewport,
            meta,
            limits,
        )
    }

    /// Executes a sandboxed study with full typed parameters, aligned secondary (MTF / multi-symbol)
    /// series, optional per-bar order-flow columns, viewport range, and instrument metadata.
    ///
    /// # Errors
    /// Returns [`WasmSandboxError`] on inconsistent input, fuel exhaustion, memory ceiling
    /// violation, guest trap, guest error code, or non-finite infinite output.
    #[allow(clippy::too_many_arguments)]
    pub fn execute_columnar_extended(
        &self,
        bars: &StudySandboxColumnarBars,
        output_count: usize,
        params: &[f64],
        str_params: &[(usize, String)],
        secondaries: &[WasmAlignedSecondary],
        order_flow: Option<&WasmOrderFlowColumns>,
        viewport: Option<(usize, usize)>,
        meta: &WasmStudyMeta,
        limits: StudySandboxLimits,
    ) -> Result<WasmMultiExecutionResult, WasmSandboxError> {
        self.execute_columnar_extended_with_liquidations(
            bars,
            output_count,
            params,
            str_params,
            secondaries,
            order_flow,
            &[],
            viewport,
            meta,
            limits,
        )
    }

    /// Executes a sandboxed study with full typed parameters, aligned secondary series,
    /// optional per-bar order-flow columns, optional multi-venue liquidation columns, viewport,
    /// and instrument metadata.
    ///
    /// # Errors
    /// Returns [`WasmSandboxError`] on inconsistent input, fuel exhaustion, memory ceiling
    /// violation, guest trap, guest error code, or non-finite infinite output.
    #[allow(clippy::too_many_arguments)]
    pub fn execute_columnar_extended_with_liquidations(
        &self,
        bars: &StudySandboxColumnarBars,
        output_count: usize,
        params: &[f64],
        str_params: &[(usize, String)],
        secondaries: &[WasmAlignedSecondary],
        order_flow: Option<&WasmOrderFlowColumns>,
        liquidations: &[WasmVenueLiquidationColumns],
        viewport: Option<(usize, usize)>,
        meta: &WasmStudyMeta,
        limits: StudySandboxLimits,
    ) -> Result<WasmMultiExecutionResult, WasmSandboxError> {
        self.execute_columnar_complete(
            bars,
            output_count,
            params,
            str_params,
            secondaries,
            order_flow,
            liquidations,
            viewport,
            meta,
            None,
            limits,
        )
    }

    /// Instantiates a persistent `run(ctx)` instance bounded by `limits` for multi-wave execution.
    ///
    /// # Errors
    /// Returns [`WasmSandboxError`] on instantiation trap or missing required exports.
    pub fn instantiate_run(
        &self,
        limits: StudySandboxLimits,
    ) -> Result<WasmRunInstance, WasmSandboxError> {
        let mut store = self.create_store(limits)?;
        let linker = Linker::<SandboxStoreState>::new(&self.engine);
        let instance = linker
            .instantiate_and_start(&mut store, &self.module)
            .map_err(|err| classify_wasmi_error(&err, true))?;
        let memory = instance
            .get_memory(&store, WASM_EXPORT_MEMORY)
            .ok_or(WasmSandboxError::MissingExport(WASM_EXPORT_MEMORY))?;
        let alloc_fn = instance
            .get_typed_func::<u32, u32>(&store, WASM_EXPORT_ALLOC)
            .map_err(|_| WasmSandboxError::MissingExport(WASM_EXPORT_ALLOC))?;
        let alloc_scratch_fn = instance
            .get_typed_func::<u32, u32>(&store, WASM_EXPORT_ALLOC_SCRATCH)
            .ok();
        let begin_wave_fn = instance
            .get_typed_func::<(), ()>(&store, WASM_EXPORT_BEGIN_WAVE)
            .ok();
        let multi_fn = instance
            .get_typed_func::<(u32, u32, u32, u32), i32>(&store, WASM_EXPORT_CALCULATE_MULTI)
            .ok();
        let single_fn = instance
            .get_typed_func::<(u32, u32, u32), i32>(&store, WASM_EXPORT_CALCULATE)
            .map_err(|_| WasmSandboxError::MissingExport(WASM_EXPORT_CALCULATE))?;
        Ok(WasmRunInstance {
            store,
            instance,
            memory,
            alloc_fn,
            alloc_scratch_fn,
            begin_wave_fn,
            single_fn,
            multi_fn,
            limits,
            transaction_generation: 0,
        })
    }

    /// Executes a sandboxed study with the complete canonical Aeris data context (`WasmExecutionExtras`).
    ///
    /// # Errors
    /// Returns [`WasmSandboxError`] on inconsistent input, fuel exhaustion, memory ceiling
    /// violation, guest trap, guest error code, or non-finite infinite output.
    #[allow(clippy::too_many_arguments)]
    pub fn execute_columnar_complete(
        &self,
        bars: &StudySandboxColumnarBars,
        output_count: usize,
        params: &[f64],
        str_params: &[(usize, String)],
        secondaries: &[WasmAlignedSecondary],
        order_flow: Option<&WasmOrderFlowColumns>,
        liquidations: &[WasmVenueLiquidationColumns],
        viewport: Option<(usize, usize)>,
        meta: &WasmStudyMeta,
        extras: Option<&WasmExecutionExtras>,
        limits: StudySandboxLimits,
    ) -> Result<WasmMultiExecutionResult, WasmSandboxError> {
        let count = output_count.clamp(1, 32);
        if !bars.is_consistent() {
            return Err(WasmSandboxError::InconsistentInputBars);
        }
        let bar_count = bars.len();
        if bar_count == 0 {
            return Ok(WasmMultiExecutionResult {
                outputs: vec![Vec::new(); count],
                scene_bytes: Vec::new(),
                fuel_consumed: 0,
                elapsed_micros: 0,
                alerts: Vec::new(),
                logs: Vec::new(),
                scene_object_count: 0,
                strategy_report: None,
            });
        }
        if bar_count > limits.max_output_points {
            return Err(WasmSandboxError::InputTooLarge {
                maximum: limits.max_output_points,
                actual: bar_count,
            });
        }
        let mut run_instance = self.instantiate_run(limits)?;
        run_instance.execute_wave(
            bars,
            count,
            params,
            str_params,
            secondaries,
            order_flow,
            liquidations,
            viewport,
            meta,
            extras,
        )
    }
}

impl WasmRunInstance {
    /// Returns the current allocated WebAssembly linear memory size in bytes.
    #[must_use]
    pub fn memory_byte_len(&self) -> usize {
        self.memory.data_size(&self.store)
    }

    /// Executes one data or viewport wave inside this persistent instance, preserving guest
    /// `ctx.state::<T>()` while resetting only the temporary host-transfer scratch arena.
    ///
    /// # Errors
    /// Returns [`WasmSandboxError`] on inconsistent input, fuel exhaustion, memory ceiling
    /// violation, guest trap, guest error code, or non-finite output.
    #[allow(clippy::too_many_arguments)]
    #[allow(clippy::too_many_lines)]
    pub fn execute_wave(
        &mut self,
        bars: &StudySandboxColumnarBars,
        output_count: usize,
        params: &[f64],
        str_params: &[(usize, String)],
        secondaries: &[WasmAlignedSecondary],
        order_flow: Option<&WasmOrderFlowColumns>,
        liquidations: &[WasmVenueLiquidationColumns],
        viewport: Option<(usize, usize)>,
        meta: &WasmStudyMeta,
        extras: Option<&WasmExecutionExtras>,
    ) -> Result<WasmMultiExecutionResult, WasmSandboxError> {
        let started_at = Instant::now();
        let count = output_count.clamp(1, 32);
        if !bars.is_consistent() {
            return Err(WasmSandboxError::InconsistentInputBars);
        }
        let bar_count = bars.len();
        if bar_count == 0 {
            return Ok(WasmMultiExecutionResult {
                outputs: vec![Vec::new(); count],
                scene_bytes: Vec::new(),
                fuel_consumed: 0,
                elapsed_micros: 0,
                alerts: Vec::new(),
                logs: Vec::new(),
                scene_object_count: 0,
                strategy_report: None,
            });
        }
        if bar_count > self.limits.max_output_points {
            return Err(WasmSandboxError::InputTooLarge {
                maximum: self.limits.max_output_points,
                actual: bar_count,
            });
        }
        self.store
            .set_fuel(self.limits.max_instruction_fuel)
            .map_err(|err| classify_wasmi_error(&err, true))?;
        let initial_fuel = self.limits.max_instruction_fuel;
        if let Some(begin_wave) = self.begin_wave_fn {
            begin_wave
                .call(&mut self.store, ())
                .map_err(|err| classify_wasmi_error(&err, false))?;
        }
        let xfer_alloc = self.alloc_scratch_fn.unwrap_or(self.alloc_fn);
        let instance = self.instance;
        let memory = self.memory;
        apply_wasm_params(instance, &mut self.store, params)?;
        if let Some(ext) = extras {
            apply_wasm_param_names(
                instance,
                &mut self.store,
                memory,
                xfer_alloc,
                &ext.param_names,
            )?;
        }
        apply_wasm_str_params(instance, &mut self.store, memory, xfer_alloc, str_params)?;
        apply_wasm_viewport(instance, &mut self.store, viewport, bar_count)?;
        apply_wasm_timestamps(
            instance,
            &mut self.store,
            memory,
            xfer_alloc,
            &bars.timestamps_unix_nanos,
        )?;
        apply_wasm_meta(instance, &mut self.store, memory, xfer_alloc, meta)?;
        apply_wasm_exec_context(instance, &mut self.store, meta)?;
        apply_wasm_theme(instance, &mut self.store, extras.and_then(|ext| ext.theme))?;
        apply_wasm_viewport_geometry(
            instance,
            &mut self.store,
            extras.and_then(|ext| ext.viewport_geometry),
        )?;
        apply_wasm_secondaries(
            instance,
            &mut self.store,
            memory,
            xfer_alloc,
            secondaries,
            bar_count,
        )?;
        if let Some(of) = order_flow {
            apply_wasm_order_flow(instance, &mut self.store, memory, xfer_alloc, of, bar_count)?;
        }
        if let Some(footprint) = extras.and_then(|ext| ext.footprint.as_ref()) {
            apply_wasm_footprint(
                instance,
                &mut self.store,
                memory,
                xfer_alloc,
                footprint,
                bar_count,
            )?;
        }
        if !liquidations.is_empty() {
            apply_wasm_liquidations(
                instance,
                &mut self.store,
                memory,
                xfer_alloc,
                liquidations,
                bar_count,
            )?;
        }
        if let Some(ext) = extras {
            apply_wasm_extras(
                instance,
                &mut self.store,
                memory,
                xfer_alloc,
                &bars.timestamps_unix_nanos,
                ext,
            )?;
        }

        let input_bytes = pack_columnar_ohlcv_f64(bars);
        let total_out_values =
            bar_count
                .checked_mul(count)
                .ok_or(WasmSandboxError::AllocationFailed {
                    requested_bytes: usize::MAX,
                })?;
        let out_byte_len = total_out_values.checked_mul(size_of::<f64>()).ok_or(
            WasmSandboxError::AllocationFailed {
                requested_bytes: usize::MAX,
            },
        )?;
        let (input_len_u32, out_len_u32, bar_count_u32, out_count_u32) = checked_wasm_sizes(
            input_bytes.len(),
            out_byte_len,
            bar_count,
            count,
            self.limits,
        )?;

        let bars_ptr = alloc_guest(
            &mut self.store,
            xfer_alloc,
            input_len_u32,
            input_bytes.len(),
        )?;
        let out_ptr = alloc_guest(&mut self.store, xfer_alloc, out_len_u32, out_byte_len)?;

        memory
            .write(&mut self.store, bars_ptr as usize, &input_bytes)
            .map_err(|_| WasmSandboxError::MemoryAccessOutOfBounds)?;
        let nan_fill: Vec<u8> = f64::NAN
            .to_le_bytes()
            .into_iter()
            .cycle()
            .take(out_byte_len)
            .collect();
        memory
            .write(&mut self.store, out_ptr as usize, &nan_fill)
            .map_err(|_| WasmSandboxError::MemoryAccessOutOfBounds)?;

        let status = if let Some(multi) = self.multi_fn {
            multi
                .call(
                    &mut self.store,
                    (bars_ptr, bar_count_u32, out_ptr, out_count_u32),
                )
                .map_err(|err| classify_wasmi_error(&err, false))?
        } else {
            self.single_fn
                .call(&mut self.store, (bars_ptr, bar_count_u32, out_ptr))
                .map_err(|err| classify_wasmi_error(&err, false))?
        };
        if status != 0 {
            return Err(WasmSandboxError::GuestError(status));
        }

        let mut raw_output = vec![0_u8; out_byte_len];
        memory
            .read(&self.store, out_ptr as usize, &mut raw_output)
            .map_err(|_| WasmSandboxError::MemoryAccessOutOfBounds)?;
        let flat = decode_output_f64_values(&raw_output, total_out_values)?;
        let outputs: Vec<Vec<Option<f64>>> = flat
            .chunks_exact(bar_count)
            .map(<[Option<f64>]>::to_vec)
            .collect();
        let scene_bytes = read_wasm_scene_buffer(instance, &mut self.store, memory)?;
        let base_strategy_cfg = extras
            .and_then(|ext| ext.strategy_config)
            .unwrap_or_default();
        let tick_size = extras
            .and_then(|ext| ext.syminfo_ext.as_ref())
            .map(|s| s.mintick)
            .filter(|&t| t.is_finite() && t > 0.0)
            .unwrap_or_else(|| 10_f64.powi(-i32::from(bars.price_scale)));
        let eff_strategy_cfg = crate::strategy::StrategyConfig {
            tick_size,
            ..base_strategy_cfg
        };
        let (alerts, logs, scene_object_count, strategy_report) = if scene_bytes.is_empty() {
            (Vec::new(), Vec::new(), 0, None)
        } else {
            let decoded =
                decode_wasm_scene_commands_with_config(&scene_bytes, bars, eff_strategy_cfg);
            (
                decoded.alerts,
                decoded.logs,
                decoded.objects.len(),
                decoded.strategy_report,
            )
        };

        let remaining_fuel = self.store.get_fuel().unwrap_or(0);
        let fuel_consumed = initial_fuel.saturating_sub(remaining_fuel);
        let elapsed_micros = u64::try_from(started_at.elapsed().as_micros()).unwrap_or(u64::MAX);
        Ok(WasmMultiExecutionResult {
            outputs,
            scene_bytes,
            fuel_consumed,
            elapsed_micros,
            alerts,
            logs,
            scene_object_count,
            strategy_report,
        })
    }
}

impl CompiledWasmStudy {
    /// Executes a single-output sandboxed study over one columnized OHLCV bar batch.
    ///
    /// # Errors
    /// Returns [`WasmSandboxError`] on failure.
    pub fn execute_columnar(
        &self,
        bars: &StudySandboxColumnarBars,
        limits: StudySandboxLimits,
    ) -> Result<WasmExecutionResult, WasmSandboxError> {
        let multi = self.execute_columnar_outputs(bars, 1, limits)?;
        Ok(WasmExecutionResult {
            values: multi.outputs.into_iter().next().unwrap_or_default(),
            fuel_consumed: multi.fuel_consumed,
        })
    }

    /// Wraps this compiled sandboxed WebAssembly module into a [`NativeStudyProgram`] that runs
    /// directly inside `StudyRuntime` with transactional rollback and generation fencing.
    #[must_use]
    pub fn into_native_program(self, limits: StudySandboxLimits) -> NativeStudyProgram {
        self.into_native_program_with_spec(1, Vec::new(), Vec::new(), Vec::new(), limits)
    }

    /// Wraps a multi-output sandboxed WebAssembly module (with optional typed setting names,
    /// fills, and horizontal reference levels) into a [`NativeStudyProgram`] that runs inside
    /// `StudyRuntime`.
    ///
    /// Writes only rows inside `context.dirty_range()` on incremental live ticks so live market
    /// updates remain O(dirty) on the persistent output trees instead of rewriting all history.
    #[must_use]
    pub fn into_native_program_with_spec(
        self,
        output_count: usize,
        param_identifiers: Vec<String>,
        fills: Vec<StudyFillSpec>,
        levels: Vec<StudyLevelSpec>,
        limits: StudySandboxLimits,
    ) -> NativeStudyProgram {
        self.into_native_program_with_spec_and_telemetry(
            output_count,
            param_identifiers,
            fills,
            levels,
            limits,
            None,
        )
    }

    /// Wraps a multi-output sandboxed WebAssembly module with optional telemetry sink so the
    /// Study Editor Console can observe live execution fuel, duration, scene counts, and `log_*`
    /// output from the running chart instance.
    #[must_use]
    pub fn into_native_program_with_spec_and_telemetry(
        self,
        output_count: usize,
        param_identifiers: Vec<String>,
        fills: Vec<StudyFillSpec>,
        levels: Vec<StudyLevelSpec>,
        limits: StudySandboxLimits,
        telemetry_sink: Option<WasmStudyTelemetrySink>,
    ) -> NativeStudyProgram {
        self.into_native_program_full(
            output_count,
            param_identifiers,
            Vec::new(),
            false,
            fills,
            levels,
            limits,
            telemetry_sink,
        )
    }

    /// Full WASM study program bridge supporting secondary MTF / multi-symbol market dependencies,
    /// per-bar order-flow columns, typed parameters, fills, levels, and live telemetry.
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn into_native_program_full(
        self,
        output_count: usize,
        param_identifiers: Vec<String>,
        secondary_specs: Vec<WasmSecondaryRequestSpec>,
        include_order_flow: bool,
        fills: Vec<StudyFillSpec>,
        levels: Vec<StudyLevelSpec>,
        limits: StudySandboxLimits,
        telemetry_sink: Option<WasmStudyTelemetrySink>,
    ) -> NativeStudyProgram {
        self.into_native_program_full_with_liquidations(
            output_count,
            param_identifiers,
            secondary_specs,
            include_order_flow,
            false,
            fills,
            levels,
            limits,
            telemetry_sink,
        )
    }

    /// Full WASM study program bridge including optional multi-venue liquidation columns.
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn into_native_program_full_with_liquidations(
        self,
        output_count: usize,
        param_identifiers: Vec<String>,
        secondary_specs: Vec<WasmSecondaryRequestSpec>,
        include_order_flow: bool,
        include_liquidations: bool,
        fills: Vec<StudyFillSpec>,
        levels: Vec<StudyLevelSpec>,
        limits: StudySandboxLimits,
        telemetry_sink: Option<WasmStudyTelemetrySink>,
    ) -> NativeStudyProgram {
        self.into_native_program_with_runtime_spec(WasmStudyRuntimeSpec {
            output_count,
            param_identifiers,
            secondary_specs,
            include_order_flow,
            include_liquidations,
            fills: fills.into_iter().map(|f| (f, None)).collect(),
            levels,
            limits,
            telemetry_sink,
            ..WasmStudyRuntimeSpec::default()
        })
    }

    /// Complete WASM study program bridge supporting native MTF, intrabar LTF, study-on-study
    /// chaining, authoritative `syminfo.*`, IANA DST calendar/sessions, BBO + L2 depth, Open
    /// Interest, Order Flow, Multi-Venue Liquidations, update cadence, gradient fills, and candles.
    #[must_use]
    #[allow(clippy::too_many_lines)]
    pub fn into_native_program_with_runtime_spec(
        self,
        spec: WasmStudyRuntimeSpec,
    ) -> NativeStudyProgram {
        let compiled = self;
        let count = spec.output_count.clamp(1, 32);
        let limits = spec.limits;
        let update_cadence = spec.update_cadence;
        let optional_secondary_inputs = spec.optional_secondary_inputs;
        let uses_viewport = spec.uses_viewport;
        // Hot execution cache synchronized by `transaction_generation` against the authoritative
        // `WasmHostTransactionState` owned by `StudyRuntime` (via `wasm_host_state_factory`).
        let persistent_instance: Arc<Mutex<Option<WasmIncrementalInstance>>> =
            Arc::new(Mutex::new(None));
        // Persistent sandbox instance for `run(ctx)` indicators (`aeris_study_calculate*`),
        // synchronized by `WasmRunTransactionState` in `intrabar_state`.
        let persistent_run_instance: Arc<Mutex<Option<WasmRunInstance>>> =
            Arc::new(Mutex::new(None));
        let program_digest = Some(spec.program_digest.unwrap_or(compiled.program_digest));

        let mut program = NativeStudyProgram::dynamic(Arc::new(
            move |context: &mut StudyExecutionContext<'_>| {
                let mut tx_state = context
                    .state_mut::<WasmHostTransactionState>()
                    .cloned()
                    .unwrap_or_default();
                let mut tx_run = context
                    .intrabar_state_mut::<WasmRunTransactionState>()
                    .cloned()
                    .unwrap_or_default();
                let Some(StudyInputSeries::Market(market)) = context.input(0) else {
                    return Err("sandboxed study requires primary market bar input".to_string());
                };
                let bars = market.bars();
                let bar_count = bars.len();
                if bar_count == 0 {
                    return Ok(());
                }
                let exec_meta = context.meta();
                let series_key = market.series();
                let timeframe_seconds = bar_period_to_seconds(series_key.period);
                let symbol = series_key.instrument_id.clone();
                let dirty = context.dirty_range();
                let dirty_start = dirty.start.min(bar_count);
                let dirty_end = dirty.end_exclusive.unwrap_or(bar_count).min(bar_count);
                let start = bar_count.saturating_sub(limits.max_output_points);
                let slice_len = bar_count - start;
                if dirty_start == 0 {
                    tx_state.keyed_scene_ids.clear();
                }

                let mut params = Vec::with_capacity(spec.param_identifiers.len());
                let mut str_params = Vec::new();
                for (idx, id) in spec.param_identifiers.iter().enumerate() {
                    match context.settings().get(id) {
                        Some(StudySettingValue::Integer(v)) => {
                            params.push(fixed_point_to_f64(*v, 0).unwrap_or(f64::NAN));
                        }
                        Some(StudySettingValue::Decimal(d) | StudySettingValue::Price(d)) => {
                            params
                                .push(fixed_point_to_f64(d.mantissa, d.scale).unwrap_or(f64::NAN));
                        }
                        Some(StudySettingValue::Boolean(b)) => {
                            params.push(if *b { 1.0 } else { 0.0 });
                        }
                        Some(StudySettingValue::Color(c)) => {
                            params.push(f64::from(c.to_rgba_u32()));
                        }
                        Some(StudySettingValue::Source(src)) => {
                            let code = match src {
                                StudySource::Open => 0.0,
                                StudySource::High => 1.0,
                                StudySource::Low => 2.0,
                                StudySource::Close => 3.0,
                                StudySource::Hl2 => 4.0,
                                StudySource::Hlc3 => 5.0,
                                StudySource::Ohlc4 => 6.0,
                                StudySource::Volume => 7.0,
                                StudySource::StudyOutput { .. } => 8.0,
                            };
                            params.push(code);
                        }
                        Some(StudySettingValue::Choice(choice)) => {
                            params.push(f64::NAN);
                            str_params.push((idx, choice.clone()));
                        }
                        Some(StudySettingValue::Text(text)) => {
                            params.push(f64::NAN);
                            str_params.push((idx, text.clone()));
                        }
                        Some(StudySettingValue::Timeframe(tf)) => {
                            let secs = match tf {
                                crate::StudyTimeframe::CurrentChart => timeframe_seconds,
                                crate::StudyTimeframe::Period(p) => bar_period_to_seconds(*p),
                            };
                            params.push(f64::from(secs));
                            str_params.push((idx, tf.to_label()));
                        }
                        Some(StudySettingValue::Session(sess)) => {
                            params.push(f64::from(sess.start_minute));
                            str_params.push((idx, sess.to_label()));
                        }
                        Some(StudySettingValue::Symbol(sym)) => {
                            params.push(f64::NAN);
                            str_params.push((idx, sym.to_label()));
                        }
                        Some(StudySettingValue::Timestamp(ts)) => {
                            #[allow(clippy::cast_precision_loss)]
                            let ts_f64 = *ts as f64;
                            params.push(ts_f64);
                        }
                        None => params.push(f64::NAN),
                    }
                }

                // Clamp to the newest `limits.max_output_points` bars if the input window is larger.
                let build_columnar =
                    |ctx: &StudyExecutionContext<'_>, start: usize, end: usize, len: usize| {
                        let Some(StudyInputSeries::Market(market)) = ctx.input(0) else {
                            return StudySandboxColumnarBars {
                                price_scale: 0,
                                quantity_scale: 0,
                                timestamps_unix_nanos: Vec::new(),
                                open: Vec::new(),
                                high: Vec::new(),
                                low: Vec::new(),
                                close: Vec::new(),
                                volume: Vec::new(),
                            };
                        };
                        let bars = market.bars();
                        let mut columnar = StudySandboxColumnarBars {
                            price_scale: bars.price_scale(),
                            quantity_scale: bars.quantity_scale(),
                            timestamps_unix_nanos: Vec::with_capacity(len),
                            open: Vec::with_capacity(len),
                            high: Vec::with_capacity(len),
                            low: Vec::with_capacity(len),
                            close: Vec::with_capacity(len),
                            volume: Vec::with_capacity(len),
                        };
                        for idx in start..end {
                            if let Some(bar) = bars.get(idx) {
                                columnar
                                    .timestamps_unix_nanos
                                    .push(bar.exchange_timestamp_unix_nanos);
                                columnar.open.push(bar.open);
                                columnar.high.push(bar.high);
                                columnar.low.push(bar.low);
                                columnar.close.push(bar.close);
                                columnar.volume.push(bar.volume);
                            }
                        }
                        columnar
                    };
                let inferred_timeframe_seconds = if timeframe_seconds > 0 {
                    timeframe_seconds
                } else {
                    let mut sample_ts = [0_i64; 16];
                    let mut sample_len = 0usize;
                    for idx in start..bar_count.min(start.saturating_add(sample_ts.len())) {
                        if let Some(bar) = bars.get(idx) {
                            sample_ts[sample_len] = bar.exchange_timestamp_unix_nanos;
                            sample_len += 1;
                        }
                    }
                    u32::try_from(estimate_bar_step_ns(&sample_ts[..sample_len]) / 1_000_000_000)
                        .unwrap_or(60)
                };
                let wasm_meta = WasmStudyMeta {
                    timeframe_seconds: inferred_timeframe_seconds,
                    price_scale: bars.price_scale(),
                    quantity_scale: bars.quantity_scale(),
                    is_realtime: exec_meta.is_realtime(),
                    is_confirmed_bar: exec_meta.is_confirmed_bar,
                    is_new_bar: exec_meta.is_new_bar,
                    symbol: symbol.clone(),
                    update_reason: exec_meta.update_reason,
                    dirty_from: exec_meta.dirty_from.saturating_sub(start),
                };
                let prev_oi_total = tx_state.last_oi_bucket_total;
                let prev_liq_total = tx_state.last_liq_bucket_total;
                if compiled.supports_incremental()
                    && spec.secondary_specs.is_empty()
                    && spec.ltf_count == 0
                    && spec.source_dep_indices.is_empty()
                    && !spec.include_order_flow
                    && !spec.include_quotes_depth
                    && !spec.include_open_interest
                    && !spec.include_liquidations
                {
                    let started_at = Instant::now();
                    let mut guard = persistent_instance
                        .lock()
                        .map_err(|_| "incremental wasm store lock poisoned".to_string())?;
                    let is_fresh_tx = dirty_start == 0 || tx_state.generation == 0;
                    let needs_restore = !is_fresh_tx
                        && guard.as_ref().is_none_or(|inst| {
                            inst.transaction_generation != tx_state.generation
                                || bar_count < inst.last_bar_count
                        });
                    if is_fresh_tx {
                        *guard = Some(
                            compiled
                                .instantiate_incremental(&params, &str_params, &wasm_meta, limits)
                                .map_err(|err| err.to_string())?,
                        );
                        tx_state.last_bar_count = 0;
                    } else if needs_restore {
                        let mut restored = compiled
                            .instantiate_incremental(&params, &str_params, &wasm_meta, limits)
                            .map_err(|err| err.to_string())?;
                        if tx_state.memory_total_bytes > 0 {
                            restored
                                .restore_memory_trimmed(
                                    tx_state.memory_total_bytes,
                                    &tx_state.memory_prefix,
                                )
                                .map_err(|err| err.to_string())?;
                        }
                        restored.last_bar_count = tx_state.last_bar_count;
                        restored.transaction_generation = tx_state.generation;
                        *guard = Some(restored);
                    }
                    let Some(inst) = guard.as_mut() else {
                        return Err("incremental wasm instance unavailable".to_string());
                    };
                    let write_from = if is_fresh_tx {
                        start
                    } else {
                        dirty_start.max(start)
                    };
                    let write_to = dirty_end.min(bar_count);
                    let price_scale = bars.price_scale();
                    let quantity_scale = bars.quantity_scale();
                    let dirty_bars: Vec<_> = (write_from..write_to)
                        .filter_map(|row| bars.get(row).copied().map(|bar| (row, bar)))
                        .collect();
                    let mut total_fuel = 0_u64;
                    let mut step_outputs: Vec<(usize, Vec<Option<f64>>)> =
                        Vec::with_capacity(dirty_bars.len());
                    for (row, bar) in dirty_bars {
                        let local = row - start;
                        let open = fixed_point_to_f64(bar.open, price_scale).unwrap_or(f64::NAN);
                        let high = fixed_point_to_f64(bar.high, price_scale).unwrap_or(f64::NAN);
                        let low = fixed_point_to_f64(bar.low, price_scale).unwrap_or(f64::NAN);
                        let close = fixed_point_to_f64(bar.close, price_scale).unwrap_or(f64::NAN);
                        let volume =
                            fixed_point_to_f64(bar.volume, quantity_scale).unwrap_or(f64::NAN);
                        let ts = bar.exchange_timestamp_unix_nanos;
                        let is_last = row + 1 == bar_count;
                        let is_new = row >= inst.last_bar_count;
                        let is_conf = !is_last || exec_meta.is_confirmed_bar;
                        match inst.step_bar(
                            local, is_new, is_conf, open, high, low, close, volume, ts, count,
                        ) {
                            Ok((vals, fuel)) => {
                                total_fuel = total_fuel.saturating_add(fuel);
                                step_outputs.push((row, vals));
                            }
                            Err(err) => {
                                let detail = err.to_string();
                                if let Some(sink) = &spec.telemetry_sink
                                    && let Ok(mut t) = sink.lock()
                                {
                                    *t = Some(WasmStudyTelemetry {
                                        fuel_consumed: total_fuel,
                                        fuel_limit: limits.max_instruction_fuel,
                                        elapsed_micros: u64::try_from(
                                            started_at.elapsed().as_micros(),
                                        )
                                        .unwrap_or(u64::MAX),
                                        bar_count: slice_len,
                                        scene_object_count: 0,
                                        alert_count: 0,
                                        logs: vec![WasmStudyLogEntry {
                                            level: WasmStudyLogLevel::Error,
                                            message: detail.clone(),
                                        }],
                                        strategy_report: None,
                                    });
                                }
                                *guard = None;
                                return Err(detail);
                            }
                        }
                    }
                    inst.last_bar_count = bar_count;
                    let scene_bytes = inst.read_scene_bytes().unwrap_or_default();
                    let (mem_total, mem_prefix) = inst.snapshot_memory_trimmed();
                    let next_gen = tx_state.generation.wrapping_add(1).max(1);
                    inst.transaction_generation = next_gen;
                    drop(guard);

                    for (row, vals) in step_outputs {
                        for (out_idx, val) in vals.into_iter().enumerate() {
                            if let Some(output) = context.output(out_idx)
                                && let Err(err) = output.set(row, val)
                            {
                                if let Ok(mut g) = persistent_instance.lock() {
                                    *g = None;
                                }
                                return Err(err);
                            }
                        }
                    }

                    let mut scene_objs = 0usize;
                    let mut alert_count = 0usize;
                    let mut logs = Vec::new();
                    let mut strategy_report = None;
                    if !scene_bytes.is_empty() {
                        let columnar = build_columnar(context, start, bar_count, slice_len);
                        let mut decoded = decode_wasm_scene_commands_with_config(
                            &scene_bytes,
                            &columnar,
                            spec.strategy_config,
                        );
                        scene_objs = decoded.objects.len();
                        alert_count = decoded.alerts.len();
                        logs = std::mem::take(&mut decoded.logs);
                        strategy_report = decoded.strategy_report.take();
                        if let Err(err) = apply_decoded_wasm_scene(
                            context,
                            decoded,
                            start,
                            write_from,
                            write_to,
                            &mut tx_state.keyed_scene_ids,
                        ) {
                            if let Ok(mut g) = persistent_instance.lock() {
                                *g = None;
                            }
                            return Err(err);
                        }
                    }
                    if let Err(err) =
                        apply_static_spec_styles(context, dirty_start, dirty_end, bar_count, &spec)
                    {
                        if let Ok(mut g) = persistent_instance.lock() {
                            *g = None;
                        }
                        return Err(err);
                    }
                    tx_state.generation = next_gen;
                    tx_state.last_bar_count = bar_count;
                    tx_state.memory_total_bytes = mem_total;
                    tx_state.memory_prefix = mem_prefix;
                    if let Some(state_slot) = context.state_mut::<WasmHostTransactionState>() {
                        *state_slot = tx_state;
                    }
                    if let Some(sink) = &spec.telemetry_sink
                        && let Ok(mut t) = sink.lock()
                    {
                        *t = Some(WasmStudyTelemetry {
                            fuel_consumed: total_fuel,
                            fuel_limit: limits.max_instruction_fuel,
                            elapsed_micros: u64::try_from(started_at.elapsed().as_micros())
                                .unwrap_or(u64::MAX),
                            bar_count: write_to.saturating_sub(write_from),
                            scene_object_count: scene_objs,
                            alert_count,
                            logs,
                            strategy_report,
                        });
                    }
                    return Ok(());
                }

                let columnar = build_columnar(context, start, bar_count, slice_len);
                let viewport = resolve_visible_bar_range(
                    &columnar.timestamps_unix_nanos,
                    context.chart_context().visible_start_unix_nanos,
                    context.chart_context().visible_end_unix_nanos,
                );

                let mut secondaries =
                    Vec::with_capacity(spec.secondary_specs.len().min(MAX_WASM_SECONDARY_SERIES));
                let mut raw_secondaries =
                    Vec::with_capacity(spec.secondary_specs.len().min(MAX_WASM_SECONDARY_SERIES));
                for (slot_idx, req) in spec
                    .secondary_specs
                    .iter()
                    .take(MAX_WASM_SECONDARY_SERIES)
                    .enumerate()
                {
                    if let Some(StudyInputSeries::Market(sec_market)) = context.input(slot_idx + 1)
                    {
                        let req_ctx = StudyRequestContext {
                            confirmation: req.confirmation,
                            gaps: req.gaps,
                        };
                        secondaries.push(align_secondary_market_to_primary(
                            &columnar.timestamps_unix_nanos,
                            sec_market,
                            req_ctx,
                        ));
                        raw_secondaries.push(build_raw_secondary_series(
                            &columnar.timestamps_unix_nanos,
                            sec_market,
                            req_ctx,
                            limits.max_output_points,
                        ));
                    } else {
                        secondaries.push(WasmAlignedSecondary {
                            open: vec![f64::NAN; slice_len],
                            high: vec![f64::NAN; slice_len],
                            low: vec![f64::NAN; slice_len],
                            close: vec![f64::NAN; slice_len],
                            volume: vec![f64::NAN; slice_len],
                        });
                        raw_secondaries.push(WasmRawSecondarySeries {
                            primary_to_secondary: vec![-1; slice_len],
                            ..WasmRawSecondarySeries::default()
                        });
                    }
                }

                let ltf_base = 1 + spec.secondary_specs.len().min(MAX_WASM_SECONDARY_SERIES);
                let mut intrabar_series =
                    Vec::with_capacity(spec.ltf_count.min(MAX_WASM_LTF_SERIES));
                for ltf_idx in 0..spec.ltf_count.min(MAX_WASM_LTF_SERIES) {
                    if let Some(StudyInputSeries::Market(ltf_market)) =
                        context.input(ltf_base + ltf_idx)
                    {
                        intrabar_series.push(build_intrabar_series(
                            &columnar.timestamps_unix_nanos,
                            ltf_market,
                            limits.max_output_points,
                        ));
                    } else {
                        intrabar_series.push(WasmIntrabarSeries {
                            spans: vec![(0, 0); slice_len],
                            ..WasmIntrabarSeries::default()
                        });
                    }
                }

                let mut source_series = Vec::with_capacity(spec.source_dep_indices.len());
                for &(param_idx, dep_input_idx) in &spec.source_dep_indices {
                    if let Some(StudyInputSeries::Output(upstream)) = context.input(dep_input_idx) {
                        let mut vals = vec![f64::NAN; slice_len];
                        let up_ts = upstream.timestamps();
                        let up_vals = upstream.values();
                        for (local_i, &ts) in columnar.timestamps_unix_nanos.iter().enumerate() {
                            if let Ok(pos) = up_ts.binary_search(&ts) {
                                vals[local_i] =
                                    up_vals.get(pos).copied().flatten().unwrap_or(f64::NAN);
                            }
                        }
                        source_series.push((param_idx, vals));
                    }
                }

                let live_primary = context.live_market(0);
                let syminfo_ext = build_extended_syminfo(
                    live_primary.and_then(
                        aeris_market_runtime::study::StudyLiveMarketData::instrument_meta,
                    ),
                    series_key,
                    columnar.price_scale,
                    spec.timezone_override.as_deref(),
                );
                let live_trades =
                    live_primary.and_then(aeris_market_runtime::study::StudyLiveMarketData::trades);
                let order_flow = spec
                    .include_order_flow
                    .then(|| aggregate_order_flow_columns(&columnar, live_trades));
                let recent_trades = spec
                    .include_order_flow
                    .then(|| build_recent_trades_snapshot(live_trades));
                let tape_profile = spec
                    .include_order_flow
                    .then(|| build_tape_profile_snapshot(live_trades));
                let book_snapshot = spec
                    .include_quotes_depth
                    .then(|| build_book_snapshot(live_primary.as_ref()));
                let mut oi_bucket_total = 0usize;
                let open_interest = spec.include_open_interest.then(|| {
                    let samples = live_primary.map_or(
                        &[][..],
                        aeris_market_runtime::study::StudyLiveMarketData::open_interest,
                    );
                    oi_bucket_total = samples.len();
                    align_open_interest_to_primary(&columnar.timestamps_unix_nanos, samples)
                });
                tx_state.last_oi_bucket_total = oi_bucket_total;
                let mut liq_bucket_total = 0usize;
                let liquidations: Vec<WasmVenueLiquidationColumns> = if spec.include_liquidations {
                    let raw_venues = live_primary.map_or(
                        &[][..],
                        aeris_market_runtime::study::StudyLiveMarketData::liquidations,
                    );
                    liq_bucket_total = raw_venues.iter().map(|v| v.samples.len()).sum();
                    align_venue_liquidations_to_primary(&columnar.timestamps_unix_nanos, raw_venues)
                } else {
                    Vec::new()
                };
                tx_state.last_liq_bucket_total = liq_bucket_total;

                let is_full_reset = exec_meta.update_reason
                    == aeris_market_runtime::study::StudyUpdateReason::Full
                    || tx_run.generation == 0
                    || tx_run.series_key.as_ref() != Some(series_key);
                if is_full_reset {
                    if tx_run.series_key.as_ref() != Some(series_key)
                        || exec_meta.update_reason
                            == aeris_market_runtime::study::StudyUpdateReason::Full
                    {
                        tx_run.footprint_cache.clear();
                    }
                    tx_run.series_key = Some(series_key.clone());
                }
                let footprint = spec.include_footprint.then(|| {
                    aggregate_footprint_soa(
                        &columnar,
                        live_trades,
                        &mut tx_run.footprint_cache,
                        syminfo_ext.mintick,
                        limits.max_output_points,
                    )
                });
                let chart_ctx = context.chart_context();

                let extras = WasmExecutionExtras {
                    param_names: spec.param_identifiers.clone(),
                    raw_secondaries,
                    intrabar_series,
                    source_series,
                    syminfo_ext: Some(syminfo_ext),
                    sessions: spec.sessions.clone(),
                    book_snapshot,
                    recent_trades,
                    tape_profile,
                    open_interest,
                    strategy_config: Some(spec.strategy_config),
                    theme: chart_ctx.theme,
                    viewport_geometry: chart_ctx.viewport,
                    footprint,
                };
                let exec_started = Instant::now();
                let mut run_guard = persistent_run_instance
                    .lock()
                    .map_err(|_| "wasm study run store lock poisoned".to_string())?;
                if is_full_reset {
                    *run_guard = Some(
                        compiled
                            .instantiate_run(limits)
                            .map_err(|e| e.to_string())?,
                    );
                } else if run_guard
                    .as_ref()
                    .is_none_or(|inst| inst.transaction_generation != tx_run.generation)
                {
                    let mut restored = compiled
                        .instantiate_run(limits)
                        .map_err(|e| e.to_string())?;
                    if tx_run.memory_total_bytes > 0 {
                        restore_memory_trimmed(
                            restored.memory,
                            &mut restored.store,
                            tx_run.memory_total_bytes,
                            &tx_run.memory_prefix,
                        )
                        .map_err(|e| e.to_string())?;
                    }
                    restored.transaction_generation = tx_run.generation;
                    *run_guard = Some(restored);
                }
                let Some(run_inst) = run_guard.as_mut() else {
                    return Err("wasm study run instance unavailable".to_string());
                };
                let result = match run_inst.execute_wave(
                    &columnar,
                    count,
                    &params,
                    &str_params,
                    &secondaries,
                    order_flow.as_ref(),
                    &liquidations,
                    viewport,
                    &wasm_meta,
                    Some(&extras),
                ) {
                    Ok(res) => {
                        let (mem_total, mem_prefix) =
                            snapshot_memory_trimmed(run_inst.memory, &run_inst.store);
                        let next_gen = tx_run.generation.wrapping_add(1).max(1);
                        run_inst.transaction_generation = next_gen;
                        tx_run.generation = next_gen;
                        tx_run.memory_total_bytes = mem_total;
                        tx_run.memory_prefix = mem_prefix;
                        drop(run_guard);
                        res
                    }
                    Err(err) => {
                        *run_guard = None;
                        drop(run_guard);
                        let detail = err.to_string();
                        if let Some(sink) = &spec.telemetry_sink
                            && let Ok(mut guard) = sink.lock()
                        {
                            let fuel_consumed = if matches!(err, WasmSandboxError::FuelExhausted) {
                                limits.max_instruction_fuel
                            } else {
                                0
                            };
                            *guard = Some(WasmStudyTelemetry {
                                fuel_consumed,
                                fuel_limit: limits.max_instruction_fuel,
                                elapsed_micros: u64::try_from(exec_started.elapsed().as_micros())
                                    .unwrap_or(u64::MAX),
                                bar_count: slice_len,
                                scene_object_count: 0,
                                alert_count: 0,
                                logs: vec![WasmStudyLogEntry {
                                    level: WasmStudyLogLevel::Error,
                                    message: detail.clone(),
                                }],
                                strategy_report: None,
                            });
                        }
                        return Err(detail);
                    }
                };

                let write_from = if (spec.include_liquidations
                    && liq_bucket_total != prev_liq_total)
                    || (spec.include_open_interest && oi_bucket_total != prev_oi_total)
                {
                    start
                } else {
                    dirty_start.max(start)
                };
                let write_to = dirty_end.min(bar_count);
                for (out_idx, series) in result.outputs.into_iter().enumerate() {
                    let Some(output) = context.output(out_idx) else {
                        break;
                    };
                    for row in write_from..write_to {
                        if let Some(&value) = series.get(row - start) {
                            output.set(row, value)?;
                        }
                    }
                }
                if !result.scene_bytes.is_empty() {
                    let decoded = decode_wasm_scene_commands_with_config(
                        &result.scene_bytes,
                        &columnar,
                        spec.strategy_config,
                    );
                    apply_decoded_wasm_scene(
                        context,
                        decoded,
                        start,
                        write_from,
                        write_to,
                        &mut tx_state.keyed_scene_ids,
                    )?;
                }
                apply_static_spec_styles(context, dirty_start, dirty_end, bar_count, &spec)?;
                if let Some(state_slot) = context.state_mut::<WasmHostTransactionState>() {
                    *state_slot = tx_state;
                }
                if let Some(run_slot) = context.intrabar_state_mut::<WasmRunTransactionState>() {
                    *run_slot = tx_run;
                }
                if let Some(sink) = &spec.telemetry_sink
                    && let Ok(mut guard) = sink.lock()
                {
                    *guard = Some(WasmStudyTelemetry {
                        fuel_consumed: result.fuel_consumed,
                        fuel_limit: limits.max_instruction_fuel,
                        elapsed_micros: result.elapsed_micros,
                        bar_count: slice_len,
                        scene_object_count: result.scene_object_count,
                        alert_count: result.alerts.len(),
                        logs: result.logs,
                        strategy_report: result.strategy_report,
                    });
                }
                Ok(())
            },
        ))
        .with_state(wasm_host_state_factory)
        .with_intrabar_state(wasm_run_state_factory)
        .with_update_cadence(update_cadence);
        if let Some(digest) = program_digest {
            program = program.with_program_digest(digest);
        }
        if optional_secondary_inputs {
            program = program.with_optional_secondary_inputs();
        }
        if uses_viewport {
            program = program.with_chart_context();
        }
        program
    }
}

fn apply_static_spec_styles(
    context: &mut StudyExecutionContext<'_>,
    dirty_start: usize,
    dirty_end: usize,
    bar_count: usize,
    spec: &WasmStudyRuntimeSpec,
) -> Result<(), String> {
    if dirty_start == 0 && dirty_end == bar_count {
        for (fill_idx, &(fill, bottom_color)) in spec.fills.iter().enumerate() {
            context.add_fill(fill)?;
            if bottom_color.is_some() {
                context.set_fill_bottom_color(fill_idx, bottom_color);
            }
        }
        for level in &spec.levels {
            context.add_level(level.clone())?;
        }
        for &(out_idx, pres) in &spec.output_presentations {
            context
                .set_output_presentation(out_idx, pres)
                .map_err(str::to_string)?;
        }
    }
    Ok(())
}

fn apply_wasm_params(
    instance: wasmi::Instance,
    store: &mut Store<SandboxStoreState>,
    params: &[f64],
) -> Result<(), WasmSandboxError> {
    if params.is_empty() {
        return Ok(());
    }
    let Ok(set_param_fn) =
        instance.get_typed_func::<(u32, f64), ()>(&*store, WASM_EXPORT_SET_PARAM)
    else {
        return Ok(());
    };
    for (idx, &val) in params.iter().take(MAX_WASM_PARAMS).enumerate() {
        if let Ok(idx_u32) = u32::try_from(idx) {
            set_param_fn
                .call(&mut *store, (idx_u32, val))
                .map_err(|err| classify_wasmi_error(&err, false))?;
        }
    }
    Ok(())
}

fn apply_wasm_str_params(
    instance: wasmi::Instance,
    store: &mut Store<SandboxStoreState>,
    memory: wasmi::Memory,
    alloc_fn: wasmi::TypedFunc<u32, u32>,
    str_params: &[(usize, String)],
) -> Result<(), WasmSandboxError> {
    if str_params.is_empty() {
        return Ok(());
    }
    let Ok(set_str_fn) =
        instance.get_typed_func::<(u32, u32, u32), ()>(&*store, WASM_EXPORT_SET_STR_PARAM)
    else {
        return Ok(());
    };
    for (idx, value) in str_params {
        if *idx >= MAX_WASM_PARAMS {
            continue;
        }
        let bytes = value.as_bytes();
        let len = bytes.len().min(MAX_WASM_STR_PARAM_BYTES);
        let (ptr, len_u32) = if len > 0 {
            let l = u32::try_from(len).unwrap_or(0);
            let p = alloc_guest(store, alloc_fn, l, len)?;
            memory
                .write(&mut *store, p as usize, &bytes[..len])
                .map_err(|_| WasmSandboxError::MemoryAccessOutOfBounds)?;
            (p, l)
        } else {
            (0, 0)
        };
        if let Ok(idx_u32) = u32::try_from(*idx) {
            set_str_fn
                .call(&mut *store, (idx_u32, ptr, len_u32))
                .map_err(|err| classify_wasmi_error(&err, false))?;
        }
    }
    Ok(())
}

fn bar_period_to_seconds(period: BarPeriod) -> u32 {
    match period {
        BarPeriod::Time { seconds } => seconds,
        BarPeriod::Session { days } => days.saturating_mul(86_400),
        _ => 0,
    }
}

fn apply_wasm_timestamps(
    instance: wasmi::Instance,
    store: &mut Store<SandboxStoreState>,
    memory: wasmi::Memory,
    alloc_fn: wasmi::TypedFunc<u32, u32>,
    timestamps: &[i64],
) -> Result<(), WasmSandboxError> {
    if timestamps.is_empty() {
        return Ok(());
    }
    let Ok(set_ts_fn) =
        instance.get_typed_func::<(u32, u32), ()>(&*store, WASM_EXPORT_SET_TIMESTAMPS)
    else {
        return Ok(());
    };
    let byte_len = timestamps.len().checked_mul(size_of::<i64>()).ok_or(
        WasmSandboxError::AllocationFailed {
            requested_bytes: usize::MAX,
        },
    )?;
    let byte_len_u32 = u32::try_from(byte_len).map_err(|_| WasmSandboxError::AllocationFailed {
        requested_bytes: byte_len,
    })?;
    let count_u32 = u32::try_from(timestamps.len()).unwrap_or(0);
    let ptr = alloc_guest(store, alloc_fn, byte_len_u32, byte_len)?;
    let mut raw = Vec::with_capacity(byte_len);
    for &ts in timestamps {
        raw.extend_from_slice(&ts.to_le_bytes());
    }
    memory
        .write(&mut *store, ptr as usize, &raw)
        .map_err(|_| WasmSandboxError::MemoryAccessOutOfBounds)?;
    set_ts_fn
        .call(&mut *store, (ptr, count_u32))
        .map_err(|err| classify_wasmi_error(&err, false))
}

fn apply_wasm_meta(
    instance: wasmi::Instance,
    store: &mut Store<SandboxStoreState>,
    memory: wasmi::Memory,
    alloc_fn: wasmi::TypedFunc<u32, u32>,
    meta: &WasmStudyMeta,
) -> Result<(), WasmSandboxError> {
    let Ok(set_meta_fn) = instance
        .get_typed_func::<(u32, u32, u32, u32, u32, u32), ()>(&*store, WASM_EXPORT_SET_META)
    else {
        return Ok(());
    };
    let mut flags = 0_u32;
    if meta.is_realtime {
        flags |= META_FLAG_REALTIME;
    }
    if meta.is_confirmed_bar {
        flags |= META_FLAG_CONFIRMED_BAR;
    }
    if meta.is_new_bar {
        flags |= META_FLAG_NEW_BAR;
    }
    let sym_bytes = meta.symbol.as_bytes();
    let sym_len = sym_bytes.len().min(MAX_WASM_SYMBOL_BYTES);
    let (sym_ptr, sym_len_u32) = if sym_len > 0 {
        let len_u32 = u32::try_from(sym_len).unwrap_or(0);
        let ptr = alloc_guest(store, alloc_fn, len_u32, sym_len)?;
        memory
            .write(&mut *store, ptr as usize, &sym_bytes[..sym_len])
            .map_err(|_| WasmSandboxError::MemoryAccessOutOfBounds)?;
        (ptr, len_u32)
    } else {
        (0, 0)
    };
    set_meta_fn
        .call(
            &mut *store,
            (
                meta.timeframe_seconds,
                u32::from(meta.price_scale),
                u32::from(meta.quantity_scale),
                flags,
                sym_ptr,
                sym_len_u32,
            ),
        )
        .map_err(|err| classify_wasmi_error(&err, false))
}

fn write_guest_slice(
    store: &mut Store<SandboxStoreState>,
    memory: wasmi::Memory,
    alloc_fn: wasmi::TypedFunc<u32, u32>,
    bytes: &[u8],
) -> Result<u32, WasmSandboxError> {
    if bytes.is_empty() {
        return Ok(0);
    }
    let len_u32 = u32::try_from(bytes.len()).map_err(|_| WasmSandboxError::AllocationFailed {
        requested_bytes: bytes.len(),
    })?;
    let ptr = alloc_guest(store, alloc_fn, len_u32, bytes.len())?;
    memory
        .write(&mut *store, ptr as usize, bytes)
        .map_err(|_| WasmSandboxError::MemoryAccessOutOfBounds)?;
    Ok(ptr)
}

fn pack_study_color_u32(c: StudyColor) -> u32 {
    u32::from_be_bytes([c.r, c.g, c.b, c.a])
}

fn apply_wasm_exec_context(
    instance: wasmi::Instance,
    store: &mut Store<SandboxStoreState>,
    meta: &WasmStudyMeta,
) -> Result<(), WasmSandboxError> {
    let Ok(set_ctx_fn) =
        instance.get_typed_func::<(u32, u32), ()>(&*store, WASM_EXPORT_SET_EXEC_CONTEXT)
    else {
        return Ok(());
    };
    let dirty_u32 = u32::try_from(meta.dirty_from).unwrap_or(u32::MAX);
    set_ctx_fn
        .call(
            &mut *store,
            (u32::from(meta.update_reason as u8), dirty_u32),
        )
        .map_err(|err| classify_wasmi_error(&err, false))
}

fn apply_wasm_theme(
    instance: wasmi::Instance,
    store: &mut Store<SandboxStoreState>,
    theme: Option<StudyThemePalette>,
) -> Result<(), WasmSandboxError> {
    let Ok(set_theme_fn) = instance
        .get_typed_func::<(u32, u32, u32, u32, u32, u32, u32, u32, u32), ()>(
            &*store,
            WASM_EXPORT_SET_THEME,
        )
    else {
        return Ok(());
    };
    let t = theme.unwrap_or_default();
    set_theme_fn
        .call(
            &mut *store,
            (
                u32::from(t.is_dark),
                pack_study_color_u32(t.bg),
                pack_study_color_u32(t.surface),
                pack_study_color_u32(t.fg),
                pack_study_color_u32(t.muted_fg),
                pack_study_color_u32(t.grid),
                pack_study_color_u32(t.bull),
                pack_study_color_u32(t.bear),
                pack_study_color_u32(t.accent),
            ),
        )
        .map_err(|err| classify_wasmi_error(&err, false))
}

fn apply_wasm_viewport_geometry(
    instance: wasmi::Instance,
    store: &mut Store<SandboxStoreState>,
    geometry: Option<StudyViewportGeometry>,
) -> Result<(), WasmSandboxError> {
    let g = geometry.unwrap_or_default();
    if let Ok(set_geom_fn) = instance
        .get_typed_func::<(f64, f64, f64, f64, f64, u32, f64, i32, f64, f64), ()>(
            &*store,
            WASM_EXPORT_SET_VIEWPORT_GEOMETRY,
        )
    {
        return set_geom_fn
            .call(
                &mut *store,
                (
                    g.pane_width_px,
                    g.pane_height_px,
                    g.dpr,
                    g.price_min,
                    g.price_max,
                    u32::from(g.is_log_scale),
                    g.bar_spacing_px,
                    g.log_logical_offset,
                    g.log_coord_offset,
                    g.x_bar0_px,
                ),
            )
            .map_err(|err| classify_wasmi_error(&err, false));
    }
    let Ok(set_geom_fn) = instance
        .get_typed_func::<(f64, f64, f64, f64, f64, u32, f64, i32, f64), ()>(
            &*store,
            WASM_EXPORT_SET_VIEWPORT_GEOMETRY,
        )
    else {
        return Ok(());
    };
    set_geom_fn
        .call(
            &mut *store,
            (
                g.pane_width_px,
                g.pane_height_px,
                g.dpr,
                g.price_min,
                g.price_max,
                u32::from(g.is_log_scale),
                g.bar_spacing_px,
                g.log_logical_offset,
                g.log_coord_offset,
            ),
        )
        .map_err(|err| classify_wasmi_error(&err, false))
}

const MAX_FOOTPRINT_LEVELS_PER_BAR: usize = 512;

fn aggregate_footprint_soa(
    bars: &StudySandboxColumnarBars,
    trades: Option<crate::StudyTradeWindow<'_>>,
    cache: &mut FootprintCache,
    mintick: f64,
    max_bars: usize,
) -> WasmFootprintSoa {
    let timestamps = &bars.timestamps_unix_nanos;
    let n = timestamps.len();
    if n == 0 {
        return WasmFootprintSoa::default();
    }
    let p_scale = trades.map_or(bars.price_scale, crate::StudyTradeWindow::price_scale);
    let q_scale = trades.map_or(bars.quantity_scale, crate::StudyTradeWindow::quantity_scale);
    let default_step = if mintick.is_finite() && mintick > 0.0 {
        mintick
    } else {
        10_f64.powi(-i32::from(p_scale))
    };

    if let Some(window) = trades {
        let mut live_bars: BTreeMap<usize, BTreeMap<i64, (i64, i64)>> = BTreeMap::new();
        let first_ts = timestamps[0];
        for sample in window.iter() {
            let sample_ts = sample.exchange_timestamp_unix_nanos;
            if sample_ts < first_ts {
                continue;
            }
            let Some(bar_idx) = timestamps
                .partition_point(|&t| t <= sample_ts)
                .checked_sub(1)
            else {
                continue;
            };
            if bar_idx >= n {
                continue;
            }
            let bins = live_bars.entry(bar_idx).or_default();
            let entry =
                if bins.len() < MAX_FOOTPRINT_LEVELS_PER_BAR || bins.contains_key(&sample.price) {
                    Some(bins.entry(sample.price).or_insert((0, 0)))
                } else {
                    None
                };
            if let Some(e) = entry {
                match sample.aggressor {
                    AggressorSide::Buy => e.0 = e.0.saturating_add(sample.quantity.max(0)),
                    AggressorSide::Sell => e.1 = e.1.saturating_add(sample.quantity.max(0)),
                    AggressorSide::Unknown => {}
                }
            }
        }
        for (bar_idx, bins) in live_bars {
            if bins.is_empty() {
                continue;
            }
            let levels = bins
                .into_iter()
                .map(|(px, (b, s))| (px, b, s))
                .collect::<Vec<_>>();
            cache.insert(timestamps[bar_idx], (default_step, levels));
        }
        let max_cached = max_bars.max(1);
        while cache.len() > max_cached {
            if let Some(oldest_ts) = cache.keys().next().copied() {
                cache.remove(&oldest_ts);
            } else {
                break;
            }
        }
    }

    let mut bar_offsets = Vec::with_capacity(n + 1);
    let mut has_data = Vec::with_capacity(n);
    let mut level_steps = Vec::with_capacity(n);
    let mut prices = Vec::new();
    let mut buy_vols = Vec::new();
    let mut sell_vols = Vec::new();
    bar_offsets.push(0_u32);
    for &ts in timestamps {
        if let Some((bar_step, levels)) = cache.get(&ts)
            && !levels.is_empty()
        {
            has_data.push(1);
            level_steps.push(*bar_step);
            for &(px_raw, b_raw, s_raw) in levels {
                prices.push(fixed_point_to_f64(px_raw, p_scale).unwrap_or(0.0));
                buy_vols.push(fixed_point_to_f64(b_raw, q_scale).unwrap_or(0.0));
                sell_vols.push(fixed_point_to_f64(s_raw, q_scale).unwrap_or(0.0));
            }
        } else {
            has_data.push(0);
            level_steps.push(0.0);
        }
        bar_offsets.push(u32::try_from(prices.len()).unwrap_or(u32::MAX));
    }

    WasmFootprintSoa {
        bar_offsets,
        has_data,
        level_steps,
        prices,
        buy_vols,
        sell_vols,
    }
}

fn pack_f64_slice_le(vals: &[f64]) -> Vec<u8> {
    let mut out = Vec::with_capacity(size_of_val(vals));
    for &v in vals {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}

fn apply_wasm_footprint(
    instance: wasmi::Instance,
    store: &mut Store<SandboxStoreState>,
    memory: wasmi::Memory,
    alloc_fn: wasmi::TypedFunc<u32, u32>,
    footprint: &WasmFootprintSoa,
    bar_count: usize,
) -> Result<(), WasmSandboxError> {
    if bar_count == 0 {
        return Ok(());
    }
    let Ok(set_fp_fn) = instance.get_typed_func::<(u32, u32, u32, u32, u32, u32, u32, u32), ()>(
        &*store,
        WASM_EXPORT_SET_FOOTPRINT,
    ) else {
        return Ok(());
    };
    let mut offsets_bytes = Vec::with_capacity(footprint.bar_offsets.len() * size_of::<u32>());
    for &off in &footprint.bar_offsets {
        offsets_bytes.extend_from_slice(&off.to_le_bytes());
    }
    let offsets_ptr = write_guest_slice(store, memory, alloc_fn, &offsets_bytes)?;
    let has_data_ptr = write_guest_slice(store, memory, alloc_fn, &footprint.has_data)?;
    let steps_ptr = write_guest_slice(
        store,
        memory,
        alloc_fn,
        &pack_f64_slice_le(&footprint.level_steps),
    )?;
    let prices_ptr = write_guest_slice(
        store,
        memory,
        alloc_fn,
        &pack_f64_slice_le(&footprint.prices),
    )?;
    let buy_ptr = write_guest_slice(
        store,
        memory,
        alloc_fn,
        &pack_f64_slice_le(&footprint.buy_vols),
    )?;
    let sell_ptr = write_guest_slice(
        store,
        memory,
        alloc_fn,
        &pack_f64_slice_le(&footprint.sell_vols),
    )?;
    let bar_count_u32 = u32::try_from(bar_count).unwrap_or(0);
    let total_levels_u32 = u32::try_from(footprint.prices.len()).unwrap_or(0);
    set_fp_fn
        .call(
            &mut *store,
            (
                offsets_ptr,
                has_data_ptr,
                steps_ptr,
                prices_ptr,
                buy_ptr,
                sell_ptr,
                bar_count_u32,
                total_levels_u32,
            ),
        )
        .map_err(|err| classify_wasmi_error(&err, false))
}

fn align_secondary_market_to_primary(
    primary_timestamps: &[i64],
    secondary: &crate::StudyMarketSeries,
    request: StudyRequestContext,
) -> WasmAlignedSecondary {
    let n = primary_timestamps.len();
    let mut open = vec![f64::NAN; n];
    let mut high = vec![f64::NAN; n];
    let mut low = vec![f64::NAN; n];
    let mut close = vec![f64::NAN; n];
    let mut volume = vec![f64::NAN; n];
    let sec_bars = secondary.bars();
    let p_scale = sec_bars.price_scale();
    let q_scale = sec_bars.quantity_scale();
    for (i, &ts) in primary_timestamps.iter().enumerate() {
        let prev_ts = i
            .checked_sub(1)
            .and_then(|p| primary_timestamps.get(p).copied());
        if let Some(sec_idx) = align_higher_timeframe_bar(ts, prev_ts, secondary, request)
            && let Some(bar) = sec_bars.get(sec_idx)
        {
            open[i] = fixed_point_to_f64(bar.open, p_scale).unwrap_or(f64::NAN);
            high[i] = fixed_point_to_f64(bar.high, p_scale).unwrap_or(f64::NAN);
            low[i] = fixed_point_to_f64(bar.low, p_scale).unwrap_or(f64::NAN);
            close[i] = fixed_point_to_f64(bar.close, p_scale).unwrap_or(f64::NAN);
            volume[i] = fixed_point_to_f64(bar.volume, q_scale).unwrap_or(f64::NAN);
        }
    }
    WasmAlignedSecondary {
        open,
        high,
        low,
        close,
        volume,
    }
}

/// Builds per-bar order-flow columns (`buy_vol`, `sell_vol`, `delta`, `trade_count`, `poc`,
/// `min_delta`, `max_delta`, `vah`, `val`, `buy_imbalances`, `sell_imbalances`).
///
/// Uses exact aggressor `Buy`/`Sell` prints from `trades` for every bar covered by the live trade
/// window, and falls back to standard OHLCV intrabar close-location polarity for historical bars
/// outside the live trade window so CVD and Bar Delta remain populated across full chart history.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn aggregate_order_flow_columns(
    bars: &StudySandboxColumnarBars,
    trades: Option<crate::StudyTradeWindow<'_>>,
) -> WasmOrderFlowColumns {
    let timestamps = &bars.timestamps_unix_nanos;
    let n = timestamps.len();
    let mut buy_vol = vec![0.0; n];
    let mut sell_vol = vec![0.0; n];
    let mut delta = vec![0.0; n];
    let mut trade_count = vec![0.0; n];
    let mut poc = vec![f64::NAN; n];
    let mut min_delta = vec![0.0; n];
    let mut max_delta = vec![0.0; n];
    let mut vah = vec![f64::NAN; n];
    let mut val = vec![f64::NAN; n];
    let mut buy_imbalances = vec![0.0; n];
    let mut sell_imbalances = vec![0.0; n];

    if let Some(window) = trades {
        let p_scale = window.price_scale();
        let q_scale = window.quantity_scale();
        // (buy_qty_raw, sell_qty_raw) per price level per bar
        let mut per_bar_bins: BTreeMap<usize, BTreeMap<i64, (i64, i64)>> = BTreeMap::new();
        let mut running_delta = vec![0.0; n];
        let mut seen_bar = vec![false; n];
        for sample in window.iter() {
            let idx = timestamps
                .partition_point(|&t| t <= sample.observed_unix_nanos)
                .checked_sub(1);
            let Some(bar_idx) = idx else {
                continue;
            };
            if bar_idx >= n {
                continue;
            }
            let qty = fixed_point_to_f64(sample.quantity, q_scale).unwrap_or(0.0);
            let bins = per_bar_bins.entry(bar_idx).or_default();
            let entry = if bins.len() < 256 || bins.contains_key(&sample.price) {
                Some(bins.entry(sample.price).or_insert((0, 0)))
            } else {
                None
            };
            match sample.aggressor {
                AggressorSide::Buy => {
                    buy_vol[bar_idx] += qty;
                    running_delta[bar_idx] += qty;
                    if let Some(e) = entry {
                        e.0 = e.0.saturating_add(sample.quantity.max(0));
                    }
                }
                AggressorSide::Sell => {
                    sell_vol[bar_idx] += qty;
                    running_delta[bar_idx] -= qty;
                    if let Some(e) = entry {
                        e.1 = e.1.saturating_add(sample.quantity.max(0));
                    }
                }
                AggressorSide::Unknown => {}
            }
            if seen_bar[bar_idx] {
                min_delta[bar_idx] = f64::min(min_delta[bar_idx], running_delta[bar_idx]);
                max_delta[bar_idx] = f64::max(max_delta[bar_idx], running_delta[bar_idx]);
            } else {
                seen_bar[bar_idx] = true;
                min_delta[bar_idx] = running_delta[bar_idx];
                max_delta[bar_idx] = running_delta[bar_idx];
            }
            trade_count[bar_idx] += 1.0;
        }
        for (bar_idx, bins) in per_bar_bins {
            let levels: Vec<(i64, i64, i64)> =
                bins.into_iter().map(|(px, (b, s))| (px, b, s)).collect();
            if levels.is_empty() {
                continue;
            }
            let mut best_pos = 0usize;
            let mut best_tot = -1_i64;
            let mut total_vol: i128 = 0;
            for (pos, &(_, b, s)) in levels.iter().enumerate() {
                let tot = b.saturating_add(s);
                total_vol += i128::from(tot);
                if tot > best_tot {
                    best_tot = tot;
                    best_pos = pos;
                }
            }
            poc[bar_idx] = fixed_point_to_f64(levels[best_pos].0, p_scale).unwrap_or(f64::NAN);

            // 70% Value Area expansion around POC
            let target = (total_vol * 70) / 100;
            let mut va_vol = i128::from(best_tot.max(0));
            let mut lo = best_pos;
            let mut hi = best_pos;
            while va_vol < target && (lo > 0 || hi + 1 < levels.len()) {
                let down_vol = if lo > 0 {
                    i128::from(levels[lo - 1].1.saturating_add(levels[lo - 1].2))
                } else {
                    -1
                };
                let up_vol = if hi + 1 < levels.len() {
                    i128::from(levels[hi + 1].1.saturating_add(levels[hi + 1].2))
                } else {
                    -1
                };
                if up_vol >= down_vol && up_vol >= 0 {
                    hi += 1;
                    va_vol += up_vol;
                } else if down_vol >= 0 {
                    lo -= 1;
                    va_vol += down_vol;
                } else {
                    break;
                }
            }
            val[bar_idx] = fixed_point_to_f64(levels[lo].0, p_scale).unwrap_or(f64::NAN);
            vah[bar_idx] = fixed_point_to_f64(levels[hi].0, p_scale).unwrap_or(f64::NAN);

            // 300% diagonal buy/sell imbalance counts
            for pair in levels.windows(2) {
                let lower = pair[0];
                let upper = pair[1];
                if upper.1 > 0 && i128::from(upper.1) >= i128::from(lower.2).saturating_mul(3) {
                    buy_imbalances[bar_idx] += 1.0;
                }
                if lower.2 > 0 && i128::from(lower.2) >= i128::from(upper.1).saturating_mul(3) {
                    sell_imbalances[bar_idx] += 1.0;
                }
            }
        }
    }

    // For historical bars with no retained live trade prints, estimate buy/sell split from
    // intrabar OHLCV close-location polarity so historical delta & CVD are never flat zero.
    for i in 0..n {
        if trade_count[i] == 0.0 {
            let vol = fixed_point_to_f64(bars.volume[i], bars.quantity_scale).unwrap_or(0.0);
            if vol > 0.0 {
                let open = fixed_point_to_f64(bars.open[i], bars.price_scale).unwrap_or(0.0);
                let high = fixed_point_to_f64(bars.high[i], bars.price_scale).unwrap_or(0.0);
                let low = fixed_point_to_f64(bars.low[i], bars.price_scale).unwrap_or(0.0);
                let close = fixed_point_to_f64(bars.close[i], bars.price_scale).unwrap_or(0.0);
                let range = high - low;
                let buy_ratio = if range > 0.0 {
                    ((close - low) / range).clamp(0.0, 1.0)
                } else if close > open {
                    1.0
                } else if close < open {
                    0.0
                } else {
                    0.5
                };
                buy_vol[i] = vol * buy_ratio;
                sell_vol[i] = vol - buy_vol[i];
                let bar_d = buy_vol[i] - sell_vol[i];
                min_delta[i] = bar_d.min(0.0);
                max_delta[i] = bar_d.max(0.0);
                let mid = (high + low + close) / 3.0;
                poc[i] = mid;
                vah[i] = mid + range * 0.35;
                val[i] = mid - range * 0.35;
            }
        }
        delta[i] = buy_vol[i] - sell_vol[i];
    }

    WasmOrderFlowColumns {
        buy_vol,
        sell_vol,
        delta,
        trade_count,
        poc,
        min_delta,
        max_delta,
        vah,
        val,
        buy_imbalances,
        sell_imbalances,
    }
}

fn pack_five_f64_columns(
    c0: &[f64],
    c1: &[f64],
    c2: &[f64],
    c3: &[f64],
    c4: &[f64],
    n: usize,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(n * 5 * size_of::<f64>());
    for col in [c0, c1, c2, c3, c4] {
        for i in 0..n {
            let v = col.get(i).copied().unwrap_or(f64::NAN);
            out.extend_from_slice(&v.to_le_bytes());
        }
    }
    out
}

fn apply_wasm_secondaries(
    instance: wasmi::Instance,
    store: &mut Store<SandboxStoreState>,
    memory: wasmi::Memory,
    alloc_fn: wasmi::TypedFunc<u32, u32>,
    secondaries: &[WasmAlignedSecondary],
    bar_count: usize,
) -> Result<(), WasmSandboxError> {
    if secondaries.is_empty() || bar_count == 0 {
        return Ok(());
    }
    let Ok(set_sec_fn) =
        instance.get_typed_func::<(u32, u32, u32), ()>(&*store, WASM_EXPORT_SET_SECONDARY)
    else {
        return Ok(());
    };
    let count_u32 = u32::try_from(bar_count).unwrap_or(0);
    for (slot, sec) in secondaries
        .iter()
        .take(MAX_WASM_SECONDARY_SERIES)
        .enumerate()
    {
        let raw = pack_five_f64_columns(
            &sec.open,
            &sec.high,
            &sec.low,
            &sec.close,
            &sec.volume,
            bar_count,
        );
        let len_u32 = u32::try_from(raw.len()).map_err(|_| WasmSandboxError::AllocationFailed {
            requested_bytes: raw.len(),
        })?;
        let ptr = alloc_guest(store, alloc_fn, len_u32, raw.len())?;
        memory
            .write(&mut *store, ptr as usize, &raw)
            .map_err(|_| WasmSandboxError::MemoryAccessOutOfBounds)?;
        let slot_u32 = u32::try_from(slot).unwrap_or(0);
        set_sec_fn
            .call(&mut *store, (slot_u32, ptr, count_u32))
            .map_err(|err| classify_wasmi_error(&err, false))?;
    }
    Ok(())
}

fn apply_wasm_order_flow(
    instance: wasmi::Instance,
    store: &mut Store<SandboxStoreState>,
    memory: wasmi::Memory,
    alloc_fn: wasmi::TypedFunc<u32, u32>,
    order_flow: &WasmOrderFlowColumns,
    bar_count: usize,
) -> Result<(), WasmSandboxError> {
    if bar_count == 0 {
        return Ok(());
    }
    let Ok(set_of_fn) =
        instance.get_typed_func::<(u32, u32), ()>(&*store, WASM_EXPORT_SET_ORDER_FLOW)
    else {
        return Ok(());
    };
    let raw = pack_five_f64_columns(
        &order_flow.buy_vol,
        &order_flow.sell_vol,
        &order_flow.delta,
        &order_flow.trade_count,
        &order_flow.poc,
        bar_count,
    );
    let len_u32 = u32::try_from(raw.len()).map_err(|_| WasmSandboxError::AllocationFailed {
        requested_bytes: raw.len(),
    })?;
    let count_u32 = u32::try_from(bar_count).unwrap_or(0);
    let ptr = alloc_guest(store, alloc_fn, len_u32, raw.len())?;
    memory
        .write(&mut *store, ptr as usize, &raw)
        .map_err(|_| WasmSandboxError::MemoryAccessOutOfBounds)?;
    set_of_fn
        .call(&mut *store, (ptr, count_u32))
        .map_err(|err| classify_wasmi_error(&err, false))?;
    if let Ok(set_of_ext_fn) =
        instance.get_typed_func::<(u32, u32), ()>(&*store, WASM_EXPORT_SET_ORDER_FLOW_EXT)
    {
        let mut raw_ext = Vec::with_capacity(bar_count * 6 * size_of::<f64>());
        for col in [
            &order_flow.min_delta,
            &order_flow.max_delta,
            &order_flow.vah,
            &order_flow.val,
            &order_flow.buy_imbalances,
            &order_flow.sell_imbalances,
        ] {
            for i in 0..bar_count {
                let v = col.get(i).copied().unwrap_or(f64::NAN);
                raw_ext.extend_from_slice(&v.to_le_bytes());
            }
        }
        let ext_len_u32 =
            u32::try_from(raw_ext.len()).map_err(|_| WasmSandboxError::AllocationFailed {
                requested_bytes: raw_ext.len(),
            })?;
        let ext_ptr = alloc_guest(store, alloc_fn, ext_len_u32, raw_ext.len())?;
        memory
            .write(&mut *store, ext_ptr as usize, &raw_ext)
            .map_err(|_| WasmSandboxError::MemoryAccessOutOfBounds)?;
        set_of_ext_fn
            .call(&mut *store, (ext_ptr, count_u32))
            .map_err(|err| classify_wasmi_error(&err, false))?;
    }
    Ok(())
}

fn build_raw_secondary_series(
    primary_timestamps: &[i64],
    secondary: &crate::StudyMarketSeries,
    request: StudyRequestContext,
    max_bars: usize,
) -> WasmRawSecondarySeries {
    let sec_bars = secondary.bars();
    let total = sec_bars.len();
    let start = total.saturating_sub(max_bars);
    let len = total.saturating_sub(start);
    let p_scale = sec_bars.price_scale();
    let q_scale = sec_bars.quantity_scale();
    let mut timestamps_unix_nanos = Vec::with_capacity(len);
    let mut open = Vec::with_capacity(len);
    let mut high = Vec::with_capacity(len);
    let mut low = Vec::with_capacity(len);
    let mut close = Vec::with_capacity(len);
    let mut volume = Vec::with_capacity(len);
    for idx in start..total {
        if let Some(bar) = sec_bars.get(idx) {
            timestamps_unix_nanos.push(bar.exchange_timestamp_unix_nanos);
            open.push(fixed_point_to_f64(bar.open, p_scale).unwrap_or(f64::NAN));
            high.push(fixed_point_to_f64(bar.high, p_scale).unwrap_or(f64::NAN));
            low.push(fixed_point_to_f64(bar.low, p_scale).unwrap_or(f64::NAN));
            close.push(fixed_point_to_f64(bar.close, p_scale).unwrap_or(f64::NAN));
            volume.push(fixed_point_to_f64(bar.volume, q_scale).unwrap_or(f64::NAN));
        }
    }
    let mut primary_to_secondary = Vec::with_capacity(primary_timestamps.len());
    for (i, &ts) in primary_timestamps.iter().enumerate() {
        let prev_ts = i
            .checked_sub(1)
            .and_then(|p| primary_timestamps.get(p).copied());
        let mapped = align_higher_timeframe_bar(ts, prev_ts, secondary, request)
            .and_then(|idx| idx.checked_sub(start))
            .and_then(|local| i32::try_from(local).ok())
            .unwrap_or(-1);
        primary_to_secondary.push(mapped);
    }
    WasmRawSecondarySeries {
        timestamps_unix_nanos,
        open,
        high,
        low,
        close,
        volume,
        primary_to_secondary,
    }
}

fn build_intrabar_series(
    primary_timestamps: &[i64],
    ltf_market: &crate::StudyMarketSeries,
    max_bars: usize,
) -> WasmIntrabarSeries {
    let ltf_bars = ltf_market.bars();
    let p_scale = ltf_bars.price_scale();
    let q_scale = ltf_bars.quantity_scale();
    let mut open = Vec::new();
    let mut high = Vec::new();
    let mut low = Vec::new();
    let mut close = Vec::new();
    let mut volume = Vec::new();
    let mut spans = Vec::with_capacity(primary_timestamps.len());
    let step_ns = estimate_bar_step_ns(primary_timestamps);
    for (i, &ts) in primary_timestamps.iter().enumerate() {
        let next_ts = primary_timestamps
            .get(i + 1)
            .copied()
            .unwrap_or_else(|| ts.saturating_add(step_ns));
        let range = intrabar_range(ts, next_ts, ltf_market);
        let start_idx = u32::try_from(close.len()).unwrap_or(0);
        let mut count = 0_u32;
        for idx in range {
            if close.len() >= max_bars.saturating_mul(8) {
                break;
            }
            if let Some(bar) = ltf_bars.get(idx) {
                open.push(fixed_point_to_f64(bar.open, p_scale).unwrap_or(f64::NAN));
                high.push(fixed_point_to_f64(bar.high, p_scale).unwrap_or(f64::NAN));
                low.push(fixed_point_to_f64(bar.low, p_scale).unwrap_or(f64::NAN));
                close.push(fixed_point_to_f64(bar.close, p_scale).unwrap_or(f64::NAN));
                volume.push(fixed_point_to_f64(bar.volume, q_scale).unwrap_or(f64::NAN));
                count = count.saturating_add(1);
            }
        }
        spans.push((start_idx, count));
    }
    WasmIntrabarSeries {
        open,
        high,
        low,
        close,
        volume,
        spans,
    }
}

fn build_extended_syminfo(
    meta: Option<crate::StudyInstrumentMeta<'_>>,
    series_key: &BarSeriesKey,
    price_scale: u8,
    timezone_override: Option<&str>,
) -> WasmExtendedSyminfo {
    let fallback_tick = 10_f64.powi(-i32::from(price_scale));
    if let Some(m) = meta {
        let tz = timezone_override
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(m.exchange_timezone);
        WasmExtendedSyminfo {
            mintick: m
                .tick_size
                .filter(|&t| t.is_finite() && t > 0.0)
                .unwrap_or(fallback_tick),
            point_value: m.point_value.unwrap_or(1.0),
            lot_size: m.lot_size.unwrap_or(1.0),
            provider_id: m.provider_id.to_string(),
            venue: m.venue_id.to_string(),
            display_symbol: m.display_symbol.to_string(),
            currency: m.currency.unwrap_or("USD").to_string(),
            asset_class: m.asset_class.to_string(),
            contract_expiry: m.contract_expiry.unwrap_or("").to_string(),
            timezone: tz.to_string(),
        }
    } else {
        WasmExtendedSyminfo {
            mintick: fallback_tick,
            point_value: 1.0,
            lot_size: 1.0,
            provider_id: series_key.provider_id.clone(),
            venue: series_key.provider_id.clone(),
            display_symbol: series_key.instrument_id.clone(),
            currency: "USD".to_string(),
            asset_class: "Unknown".to_string(),
            contract_expiry: String::new(),
            timezone: timezone_override.unwrap_or("UTC").to_string(),
        }
    }
}

/// Packs up to [`MAX_WASM_RECENT_TRADES`] newest live trade prints into a flat stride-4 `f64`
/// buffer (`[time_ms, price, qty, side]`, newest print at index `0`) for `super::tape::*`.
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn build_recent_trades_snapshot(trades: Option<crate::StudyTradeWindow<'_>>) -> Vec<f64> {
    let Some(window) = trades else {
        return Vec::new();
    };
    let p_scale = window.price_scale();
    let q_scale = window.quantity_scale();
    let total = window.len();
    let skip = total.saturating_sub(MAX_WASM_RECENT_TRADES);
    let mut collected: Vec<(f64, f64, f64, f64)> =
        Vec::with_capacity(total.saturating_sub(skip).min(MAX_WASM_RECENT_TRADES));
    for sample in window.iter().skip(skip) {
        let (Some(price), Some(qty)) = (
            fixed_point_to_f64(sample.price, p_scale),
            fixed_point_to_f64(sample.quantity, q_scale),
        ) else {
            continue;
        };
        let time_ms = (sample.observed_unix_nanos / 1_000_000) as f64;
        let side = match sample.aggressor {
            AggressorSide::Buy => 1.0,
            AggressorSide::Sell => -1.0,
            AggressorSide::Unknown => 0.0,
        };
        collected.push((time_ms, price, qty, side));
    }
    let mut packed = Vec::with_capacity(collected.len() * 4);
    for (time_ms, price, qty, side) in collected.into_iter().rev() {
        packed.push(time_ms);
        packed.push(price);
        packed.push(qty);
        packed.push(side);
    }
    packed
}

/// Aggregates the entire retained live trade window (up to 65,536 trades) by exact price level
/// into a bounded stride-4 `f64` buffer (`[price, buy_vol, sell_vol, trade_count]`, sorted by
/// ascending price). When distinct prices exceed [`MAX_WASM_TAPE_LEVELS`], levels are merged into
/// uniform price buckets covering `[min_price, max_price]` so no volume is ever dropped.
#[must_use]
pub fn build_tape_profile_snapshot(trades: Option<crate::StudyTradeWindow<'_>>) -> Vec<f64> {
    let Some(window) = trades else {
        return Vec::new();
    };
    if window.is_empty() {
        return Vec::new();
    }
    let p_scale = window.price_scale();
    let q_scale = window.quantity_scale();
    let mut exact: BTreeMap<i64, (f64, f64, f64)> = BTreeMap::new();
    let mut min_raw = i64::MAX;
    let mut max_raw = i64::MIN;
    for sample in window.iter() {
        let Some(qty) = fixed_point_to_f64(sample.quantity, q_scale) else {
            continue;
        };
        if !qty.is_finite() || qty <= 0.0 {
            continue;
        }
        min_raw = min_raw.min(sample.price);
        max_raw = max_raw.max(sample.price);
        let entry = exact.entry(sample.price).or_insert((0.0, 0.0, 0.0));
        match sample.aggressor {
            AggressorSide::Buy => entry.0 += qty,
            AggressorSide::Sell => entry.1 += qty,
            AggressorSide::Unknown => {
                entry.0 += qty * 0.5;
                entry.1 += qty * 0.5;
            }
        }
        entry.2 += 1.0;
    }
    if exact.is_empty() {
        return Vec::new();
    }
    if exact.len() <= MAX_WASM_TAPE_LEVELS {
        let mut packed = Vec::with_capacity(exact.len() * 4);
        for (raw_price, (buy_v, sell_v, count)) in exact {
            let Some(price) = fixed_point_to_f64(raw_price, p_scale) else {
                continue;
            };
            packed.extend_from_slice(&[price, buy_v, sell_v, count]);
        }
        return packed;
    }

    // Coalesce into MAX_WASM_TAPE_LEVELS uniform buckets spanning [min_raw, max_raw].
    let span = u128::from(max_raw.abs_diff(min_raw)).max(1);
    let bucket_count = MAX_WASM_TAPE_LEVELS;
    let last_bucket = u128::try_from(bucket_count - 1).unwrap_or(0);
    let mut buckets = vec![(0.0_f64, 0.0_f64, 0.0_f64, 0.0_f64); bucket_count];
    for (raw_price, (buy_v, sell_v, count)) in exact {
        let Some(price) = fixed_point_to_f64(raw_price, p_scale) else {
            continue;
        };
        let offset = u128::from(raw_price.abs_diff(min_raw));
        let scaled = (offset * last_bucket + span / 2) / span;
        let idx = usize::try_from(scaled)
            .unwrap_or(bucket_count - 1)
            .min(bucket_count - 1);
        let vol = buy_v + sell_v;
        buckets[idx].0 += price * vol;
        buckets[idx].1 += buy_v;
        buckets[idx].2 += sell_v;
        buckets[idx].3 += count;
    }
    let mut packed = Vec::with_capacity(bucket_count * 4);
    for (weighted_px, buy_v, sell_v, count) in buckets {
        let tot = buy_v + sell_v;
        if tot > 0.0 {
            packed.extend_from_slice(&[weighted_px / tot, buy_v, sell_v, count]);
        }
    }
    packed
}

fn build_book_snapshot(live: Option<&crate::StudyLiveMarketData<'_>>) -> WasmBookSnapshot {
    let Some(live) = live else {
        return WasmBookSnapshot::default();
    };
    let mut snap = WasmBookSnapshot {
        bid_price: f64::NAN,
        bid_qty: f64::NAN,
        ask_price: f64::NAN,
        ask_qty: f64::NAN,
        bids: Vec::new(),
        asks: Vec::new(),
    };
    if let Some(q) = live.quote() {
        let p_scale = q.price_scale();
        let q_scale = q.quantity_scale();
        if let Some(b) = q.bid() {
            snap.bid_price = fixed_point_to_f64(b.price, p_scale).unwrap_or(f64::NAN);
            snap.bid_qty = b
                .quantity
                .and_then(|qty| fixed_point_to_f64(qty, q_scale))
                .unwrap_or(f64::NAN);
        }
        if let Some(a) = q.ask() {
            snap.ask_price = fixed_point_to_f64(a.price, p_scale).unwrap_or(f64::NAN);
            snap.ask_qty = a
                .quantity
                .and_then(|qty| fixed_point_to_f64(qty, q_scale))
                .unwrap_or(f64::NAN);
        }
    }
    if let Some(depth) = live.depth() {
        let p_scale = depth.price_scale();
        let q_scale = depth.quantity_scale();
        snap.bids = depth
            .bids()
            .take(MAX_WASM_BOOK_LEVELS)
            .map(|lvl| {
                (
                    fixed_point_to_f64(lvl.price, p_scale).unwrap_or(f64::NAN),
                    fixed_point_to_f64(lvl.quantity, q_scale).unwrap_or(f64::NAN),
                )
            })
            .collect();
        snap.asks = depth
            .asks()
            .take(MAX_WASM_BOOK_LEVELS)
            .map(|lvl| {
                (
                    fixed_point_to_f64(lvl.price, p_scale).unwrap_or(f64::NAN),
                    fixed_point_to_f64(lvl.quantity, q_scale).unwrap_or(f64::NAN),
                )
            })
            .collect();
        if !snap.bid_price.is_finite()
            && let Some(&(px, qty)) = snap.bids.first()
        {
            snap.bid_price = px;
            snap.bid_qty = qty;
        }
        if !snap.ask_price.is_finite()
            && let Some(&(px, qty)) = snap.asks.first()
        {
            snap.ask_price = px;
            snap.ask_qty = qty;
        }
    }
    snap
}

fn align_open_interest_to_primary(
    primary_timestamps: &[i64],
    samples: &[StudyOpenInterestSample],
) -> WasmOpenInterestColumns {
    let n = primary_timestamps.len();
    let mut open = vec![f64::NAN; n];
    let mut high = vec![f64::NAN; n];
    let mut low = vec![f64::NAN; n];
    let mut close = vec![f64::NAN; n];
    if n == 0 || samples.is_empty() {
        return WasmOpenInterestColumns {
            open,
            high,
            low,
            close,
        };
    }
    for sample in samples {
        let Some(idx) = primary_timestamps
            .partition_point(|&t| t <= sample.timestamp_unix_nanos)
            .checked_sub(1)
        else {
            continue;
        };
        if idx >= n || !sample.close.is_finite() {
            continue;
        }
        if open[idx].is_finite() {
            high[idx] = high[idx].max(sample.high);
            low[idx] = low[idx].min(sample.low);
        } else {
            open[idx] = sample.open;
            high[idx] = sample.high;
            low[idx] = sample.low;
        }
        close[idx] = sample.close;
    }
    let mut last = f64::NAN;
    for i in 0..n {
        if close[i].is_finite() {
            last = close[i];
        } else if last.is_finite() {
            open[i] = last;
            high[i] = last;
            low[i] = last;
            close[i] = last;
        }
    }
    WasmOpenInterestColumns {
        open,
        high,
        low,
        close,
    }
}

fn apply_wasm_param_names(
    instance: wasmi::Instance,
    store: &mut Store<SandboxStoreState>,
    memory: wasmi::Memory,
    alloc_fn: wasmi::TypedFunc<u32, u32>,
    names: &[String],
) -> Result<(), WasmSandboxError> {
    if names.is_empty() {
        return Ok(());
    }
    let Ok(set_name_fn) =
        instance.get_typed_func::<(u32, u32, u32), ()>(&*store, WASM_EXPORT_SET_PARAM_NAME)
    else {
        return Ok(());
    };
    for (idx, name) in names.iter().take(MAX_WASM_PARAMS).enumerate() {
        let bytes = name.as_bytes();
        let len = bytes.len().min(64);
        if len == 0 {
            continue;
        }
        let len_u32 = u32::try_from(len).unwrap_or(0);
        let ptr = alloc_guest(store, alloc_fn, len_u32, len)?;
        memory
            .write(&mut *store, ptr as usize, &bytes[..len])
            .map_err(|_| WasmSandboxError::MemoryAccessOutOfBounds)?;
        set_name_fn
            .call(&mut *store, (u32::try_from(idx).unwrap_or(0), ptr, len_u32))
            .map_err(|err| classify_wasmi_error(&err, false))?;
    }
    Ok(())
}

#[allow(clippy::too_many_lines)]
fn apply_wasm_extras(
    instance: wasmi::Instance,
    store: &mut Store<SandboxStoreState>,
    memory: wasmi::Memory,
    alloc_fn: wasmi::TypedFunc<u32, u32>,
    primary_timestamps: &[i64],
    extras: &WasmExecutionExtras,
) -> Result<(), WasmSandboxError> {
    let prim_len = primary_timestamps.len();
    let prim_len_u32 = u32::try_from(prim_len).unwrap_or(0);

    // 1. Unexpanded native secondary bars + alignment index map
    if !extras.raw_secondaries.is_empty()
        && let Ok(set_raw_fn) = instance.get_typed_func::<(u32, u32, u32, u32, u32, u32), ()>(
            &*store,
            WASM_EXPORT_SET_SECONDARY_RAW,
        )
    {
        for (slot, raw) in extras
            .raw_secondaries
            .iter()
            .take(MAX_WASM_SECONDARY_SERIES)
            .enumerate()
        {
            let sec_len = raw.close.len();
            if sec_len == 0 {
                continue;
            }
            let bars_bytes = pack_five_f64_columns(
                &raw.open,
                &raw.high,
                &raw.low,
                &raw.close,
                &raw.volume,
                sec_len,
            );
            let bars_ptr = alloc_guest(
                store,
                alloc_fn,
                u32::try_from(bars_bytes.len()).unwrap_or(0),
                bars_bytes.len(),
            )?;
            memory
                .write(&mut *store, bars_ptr as usize, &bars_bytes)
                .map_err(|_| WasmSandboxError::MemoryAccessOutOfBounds)?;

            let mut ts_bytes = Vec::with_capacity(sec_len * size_of::<i64>());
            for &ts in &raw.timestamps_unix_nanos {
                ts_bytes.extend_from_slice(&ts.to_le_bytes());
            }
            let ts_ptr = alloc_guest(
                store,
                alloc_fn,
                u32::try_from(ts_bytes.len()).unwrap_or(0),
                ts_bytes.len(),
            )?;
            memory
                .write(&mut *store, ts_ptr as usize, &ts_bytes)
                .map_err(|_| WasmSandboxError::MemoryAccessOutOfBounds)?;

            let mut align_bytes = Vec::with_capacity(prim_len * size_of::<i32>());
            for i in 0..prim_len {
                let m = raw.primary_to_secondary.get(i).copied().unwrap_or(-1);
                align_bytes.extend_from_slice(&m.to_le_bytes());
            }
            let align_ptr = alloc_guest(
                store,
                alloc_fn,
                u32::try_from(align_bytes.len()).unwrap_or(0),
                align_bytes.len(),
            )?;
            memory
                .write(&mut *store, align_ptr as usize, &align_bytes)
                .map_err(|_| WasmSandboxError::MemoryAccessOutOfBounds)?;

            set_raw_fn
                .call(
                    &mut *store,
                    (
                        u32::try_from(slot).unwrap_or(0),
                        bars_ptr,
                        u32::try_from(sec_len).unwrap_or(0),
                        ts_ptr,
                        align_ptr,
                        prim_len_u32,
                    ),
                )
                .map_err(|err| classify_wasmi_error(&err, false))?;
        }
    }

    // 2. Lower-timeframe intrabar sub-slices
    if !extras.intrabar_series.is_empty()
        && let Ok(set_ltf_fn) = instance
            .get_typed_func::<(u32, u32, u32, u32, u32), ()>(&*store, WASM_EXPORT_SET_LTF_SERIES)
    {
        for (slot, ltf) in extras
            .intrabar_series
            .iter()
            .take(MAX_WASM_LTF_SERIES)
            .enumerate()
        {
            let ltf_len = ltf.close.len();
            if ltf_len == 0 {
                continue;
            }
            let bars_bytes = pack_five_f64_columns(
                &ltf.open,
                &ltf.high,
                &ltf.low,
                &ltf.close,
                &ltf.volume,
                ltf_len,
            );
            let bars_ptr = alloc_guest(
                store,
                alloc_fn,
                u32::try_from(bars_bytes.len()).unwrap_or(0),
                bars_bytes.len(),
            )?;
            memory
                .write(&mut *store, bars_ptr as usize, &bars_bytes)
                .map_err(|_| WasmSandboxError::MemoryAccessOutOfBounds)?;

            let mut spans_bytes = Vec::with_capacity(prim_len * 2 * size_of::<u32>());
            for i in 0..prim_len {
                let (s, c) = ltf.spans.get(i).copied().unwrap_or((0, 0));
                spans_bytes.extend_from_slice(&s.to_le_bytes());
                spans_bytes.extend_from_slice(&c.to_le_bytes());
            }
            let spans_ptr = alloc_guest(
                store,
                alloc_fn,
                u32::try_from(spans_bytes.len()).unwrap_or(0),
                spans_bytes.len(),
            )?;
            memory
                .write(&mut *store, spans_ptr as usize, &spans_bytes)
                .map_err(|_| WasmSandboxError::MemoryAccessOutOfBounds)?;

            set_ltf_fn
                .call(
                    &mut *store,
                    (
                        u32::try_from(slot).unwrap_or(0),
                        bars_ptr,
                        u32::try_from(ltf_len).unwrap_or(0),
                        spans_ptr,
                        prim_len_u32,
                    ),
                )
                .map_err(|err| classify_wasmi_error(&err, false))?;
        }
    }

    // 3. Study-on-study upstream output series
    if !extras.source_series.is_empty()
        && let Ok(set_src_fn) =
            instance.get_typed_func::<(u32, u32, u32), ()>(&*store, WASM_EXPORT_SET_SOURCE_SERIES)
    {
        for (param_idx, values) in &extras.source_series {
            if values.is_empty() {
                continue;
            }
            let mut raw = Vec::with_capacity(values.len() * size_of::<f64>());
            for &v in values {
                raw.extend_from_slice(&v.to_le_bytes());
            }
            let ptr = alloc_guest(
                store,
                alloc_fn,
                u32::try_from(raw.len()).unwrap_or(0),
                raw.len(),
            )?;
            memory
                .write(&mut *store, ptr as usize, &raw)
                .map_err(|_| WasmSandboxError::MemoryAccessOutOfBounds)?;
            set_src_fn
                .call(
                    &mut *store,
                    (
                        u32::try_from(*param_idx).unwrap_or(0),
                        ptr,
                        u32::try_from(values.len()).unwrap_or(0),
                    ),
                )
                .map_err(|err| classify_wasmi_error(&err, false))?;
        }
    }

    // 4. Authoritative syminfo.* metadata
    if let Some(sym) = &extras.syminfo_ext
        && let Ok(set_sym_fn) = instance
            .get_typed_func::<(f64, f64, f64, u32, u32), ()>(&*store, WASM_EXPORT_SET_SYMINFO_EXT)
    {
        let packed = format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}",
            sym.provider_id,
            sym.venue,
            sym.display_symbol,
            sym.currency,
            sym.asset_class,
            sym.contract_expiry,
            sym.timezone,
        );
        let bytes = packed.as_bytes();
        let len_u32 = u32::try_from(bytes.len()).unwrap_or(0);
        let ptr = alloc_guest(store, alloc_fn, len_u32, bytes.len())?;
        memory
            .write(&mut *store, ptr as usize, bytes)
            .map_err(|_| WasmSandboxError::MemoryAccessOutOfBounds)?;
        set_sym_fn
            .call(
                &mut *store,
                (sym.mintick, sym.point_value, sym.lot_size, ptr, len_u32),
            )
            .map_err(|err| classify_wasmi_error(&err, false))?;
    }

    // 5. IANA DST-aware civil calendar & session bitmasks
    if prim_len > 0
        && let Ok(set_tc_fn) =
            instance.get_typed_func::<(u32, u32, u32), ()>(&*store, WASM_EXPORT_SET_TIME_CONTEXT)
    {
        let tz: Tz = extras
            .syminfo_ext
            .as_ref()
            .and_then(|s| s.timezone.parse::<Tz>().ok())
            .unwrap_or(Tz::UTC);
        let mut civil_bytes = Vec::with_capacity(prim_len * size_of::<u64>());
        let mut mask_bytes = Vec::with_capacity(prim_len);
        for &ts_ns in primary_timestamps {
            let secs = ts_ns.div_euclid(1_000_000_000);
            let nsecs = u32::try_from(ts_ns.rem_euclid(1_000_000_000)).unwrap_or(0);
            let utc_dt = Utc
                .timestamp_opt(secs, nsecs)
                .single()
                .unwrap_or_else(|| Utc.timestamp_opt(0, 0).unwrap());
            let local = utc_dt.with_timezone(&tz);
            let year = u64::try_from(local.year().clamp(0, 65_535)).unwrap_or(1970);
            let month = u64::from(local.month());
            let day = u64::from(local.day());
            let hour = u64::from(local.hour());
            let minute = u64::from(local.minute());
            let second = u64::from(local.second());
            let weekday = u64::from(local.weekday().number_from_monday());
            let packed = (year << 48)
                | (month << 40)
                | (day << 32)
                | (hour << 24)
                | (minute << 16)
                | (second << 8)
                | weekday;
            civil_bytes.extend_from_slice(&packed.to_le_bytes());

            let min_of_day = u16::try_from(local.hour() * 60 + local.minute()).unwrap_or(0);
            let mut mask = 0_u8;
            for (bit, sess) in extras.sessions.iter().take(MAX_WASM_SESSIONS).enumerate() {
                if sess.contains_minute(min_of_day) {
                    mask |= 1_u8 << bit;
                }
            }
            mask_bytes.push(mask);
        }
        let civil_ptr = alloc_guest(
            store,
            alloc_fn,
            u32::try_from(civil_bytes.len()).unwrap_or(0),
            civil_bytes.len(),
        )?;
        memory
            .write(&mut *store, civil_ptr as usize, &civil_bytes)
            .map_err(|_| WasmSandboxError::MemoryAccessOutOfBounds)?;
        let mask_ptr = alloc_guest(
            store,
            alloc_fn,
            u32::try_from(mask_bytes.len()).unwrap_or(0),
            mask_bytes.len(),
        )?;
        memory
            .write(&mut *store, mask_ptr as usize, &mask_bytes)
            .map_err(|_| WasmSandboxError::MemoryAccessOutOfBounds)?;
        set_tc_fn
            .call(&mut *store, (civil_ptr, mask_ptr, prim_len_u32))
            .map_err(|err| classify_wasmi_error(&err, false))?;
    }

    // 6. Live BBO + L2 Order Book Snapshot
    if let Some(book) = &extras.book_snapshot
        && let Ok(set_book_fn) = instance.get_typed_func::<(f64, f64, f64, f64, u32, u32), ()>(
            &*store,
            WASM_EXPORT_SET_BOOK_SNAPSHOT,
        )
    {
        let level_count = book
            .bids
            .len()
            .max(book.asks.len())
            .min(MAX_WASM_BOOK_LEVELS);
        let (levels_ptr, level_count_u32) = if level_count > 0 {
            let mut raw = Vec::with_capacity(level_count * 4 * size_of::<f64>());
            for i in 0..level_count {
                let (bp, bq) = book.bids.get(i).copied().unwrap_or((f64::NAN, 0.0));
                let (ap, aq) = book.asks.get(i).copied().unwrap_or((f64::NAN, 0.0));
                raw.extend_from_slice(&bp.to_le_bytes());
                raw.extend_from_slice(&bq.to_le_bytes());
                raw.extend_from_slice(&ap.to_le_bytes());
                raw.extend_from_slice(&aq.to_le_bytes());
            }
            let ptr = alloc_guest(
                store,
                alloc_fn,
                u32::try_from(raw.len()).unwrap_or(0),
                raw.len(),
            )?;
            memory
                .write(&mut *store, ptr as usize, &raw)
                .map_err(|_| WasmSandboxError::MemoryAccessOutOfBounds)?;
            (ptr, u32::try_from(level_count).unwrap_or(0))
        } else {
            (0, 0)
        };
        set_book_fn
            .call(
                &mut *store,
                (
                    book.bid_price,
                    book.bid_qty,
                    book.ask_price,
                    book.ask_qty,
                    levels_ptr,
                    level_count_u32,
                ),
            )
            .map_err(|err| classify_wasmi_error(&err, false))?;
    }

    // 6b. Live Recent Trade Prints (Time & Sales tape)
    if let Some(trades) = &extras.recent_trades
        && let Ok(set_trades_fn) =
            instance.get_typed_func::<(u32, u32), ()>(&*store, WASM_EXPORT_SET_RECENT_TRADES)
    {
        let trade_count = (trades.len() / 4).min(MAX_WASM_RECENT_TRADES);
        let (trades_ptr, trade_count_u32) = if trade_count > 0 {
            let mut raw = Vec::with_capacity(trade_count * 4 * size_of::<f64>());
            for &val in trades.iter().take(trade_count * 4) {
                raw.extend_from_slice(&val.to_le_bytes());
            }
            let ptr = alloc_guest(
                store,
                alloc_fn,
                u32::try_from(raw.len()).unwrap_or(0),
                raw.len(),
            )?;
            memory
                .write(&mut *store, ptr as usize, &raw)
                .map_err(|_| WasmSandboxError::MemoryAccessOutOfBounds)?;
            (ptr, u32::try_from(trade_count).unwrap_or(0))
        } else {
            (0, 0)
        };
        set_trades_fn
            .call(&mut *store, (trades_ptr, trade_count_u32))
            .map_err(|err| classify_wasmi_error(&err, false))?;
    }

    // 6c. Full-window price-aggregated Live Tape Profile
    if let Some(levels) = &extras.tape_profile
        && let Ok(set_profile_fn) =
            instance.get_typed_func::<(u32, u32), ()>(&*store, WASM_EXPORT_SET_TAPE_PROFILE)
    {
        let level_count = (levels.len() / 4).min(MAX_WASM_TAPE_LEVELS);
        let (levels_ptr, level_count_u32) = if level_count > 0 {
            let mut raw = Vec::with_capacity(level_count * 4 * size_of::<f64>());
            for &val in levels.iter().take(level_count * 4) {
                raw.extend_from_slice(&val.to_le_bytes());
            }
            let ptr = alloc_guest(
                store,
                alloc_fn,
                u32::try_from(raw.len()).unwrap_or(0),
                raw.len(),
            )?;
            memory
                .write(&mut *store, ptr as usize, &raw)
                .map_err(|_| WasmSandboxError::MemoryAccessOutOfBounds)?;
            (ptr, u32::try_from(level_count).unwrap_or(0))
        } else {
            (0, 0)
        };
        set_profile_fn
            .call(&mut *store, (levels_ptr, level_count_u32))
            .map_err(|err| classify_wasmi_error(&err, false))?;
    }

    // 7. Open Interest OHLC
    if let Some(oi) = &extras.open_interest
        && prim_len > 0
        && let Ok(set_oi_fn) =
            instance.get_typed_func::<(u32, u32), ()>(&*store, WASM_EXPORT_SET_OPEN_INTEREST)
    {
        let mut raw = Vec::with_capacity(prim_len * 4 * size_of::<f64>());
        for col in [&oi.open, &oi.high, &oi.low, &oi.close] {
            for i in 0..prim_len {
                let v = col.get(i).copied().unwrap_or(f64::NAN);
                raw.extend_from_slice(&v.to_le_bytes());
            }
        }
        let ptr = alloc_guest(
            store,
            alloc_fn,
            u32::try_from(raw.len()).unwrap_or(0),
            raw.len(),
        )?;
        memory
            .write(&mut *store, ptr as usize, &raw)
            .map_err(|_| WasmSandboxError::MemoryAccessOutOfBounds)?;
        set_oi_fn
            .call(&mut *store, (ptr, prim_len_u32))
            .map_err(|err| classify_wasmi_error(&err, false))?;
    }

    Ok(())
}

/// Aligns venue-attributed bar liquidation samples to `primary_timestamps` (`[t_i, t_{i+1})`).
#[must_use]
pub fn align_venue_liquidations_to_primary(
    primary_timestamps: &[i64],
    venues: &[StudyVenueLiquidations],
) -> Vec<WasmVenueLiquidationColumns> {
    let n = primary_timestamps.len();
    if n == 0 || venues.is_empty() {
        return Vec::new();
    }
    let step_ns = estimate_bar_step_ns(primary_timestamps);
    venues
        .iter()
        .take(MAX_WASM_LIQUIDATION_VENUES)
        .map(|venue| {
            let mut long_usd = vec![0.0; n];
            let mut short_usd = vec![0.0; n];
            let mut long_contracts = vec![0.0; n];
            let mut short_contracts = vec![0.0; n];
            for sample in &venue.samples {
                let Some(idx) = primary_timestamps
                    .partition_point(|&t| t <= sample.timestamp_unix_nanos)
                    .checked_sub(1)
                else {
                    continue;
                };
                if idx >= n {
                    continue;
                }
                let upper_exclusive =
                    primary_timestamps.get(idx + 1).copied().unwrap_or_else(|| {
                        primary_timestamps[idx].saturating_add(step_ns.saturating_mul(2))
                    });
                if sample.timestamp_unix_nanos < upper_exclusive {
                    if sample.long_usd.is_finite() && sample.long_usd > 0.0 {
                        long_usd[idx] += sample.long_usd;
                    }
                    if sample.short_usd.is_finite() && sample.short_usd > 0.0 {
                        short_usd[idx] += sample.short_usd;
                    }
                    if sample.long_contracts.is_finite() && sample.long_contracts > 0.0 {
                        long_contracts[idx] += sample.long_contracts;
                    }
                    if sample.short_contracts.is_finite() && sample.short_contracts > 0.0 {
                        short_contracts[idx] += sample.short_contracts;
                    }
                }
            }
            WasmVenueLiquidationColumns {
                venue_id: venue.venue_id.to_string(),
                long_usd,
                short_usd,
                long_contracts,
                short_contracts,
            }
        })
        .collect()
}

fn apply_wasm_liquidations(
    instance: wasmi::Instance,
    store: &mut Store<SandboxStoreState>,
    memory: wasmi::Memory,
    alloc_fn: wasmi::TypedFunc<u32, u32>,
    venues: &[WasmVenueLiquidationColumns],
    bar_count: usize,
) -> Result<(), WasmSandboxError> {
    if bar_count == 0 || venues.is_empty() {
        return Ok(());
    }
    let Ok(set_liq_fn) = instance
        .get_typed_func::<(u32, u32, u32, u32, u32), ()>(&*store, WASM_EXPORT_SET_LIQUIDATIONS)
    else {
        return Ok(());
    };
    let count_u32 = u32::try_from(bar_count).unwrap_or(0);
    for (slot, venue) in venues.iter().take(MAX_WASM_LIQUIDATION_VENUES).enumerate() {
        let name_bytes = venue.venue_id.as_bytes();
        let name_len = name_bytes.len().min(32);
        let (name_ptr, name_len_u32) = if name_len > 0 {
            let nl = u32::try_from(name_len).unwrap_or(0);
            let np = alloc_guest(store, alloc_fn, nl, name_len)?;
            memory
                .write(&mut *store, np as usize, &name_bytes[..name_len])
                .map_err(|_| WasmSandboxError::MemoryAccessOutOfBounds)?;
            (np, nl)
        } else {
            (0, 0)
        };
        let mut raw = Vec::with_capacity(bar_count * 4 * size_of::<f64>());
        for col in [
            &venue.long_usd,
            &venue.short_usd,
            &venue.long_contracts,
            &venue.short_contracts,
        ] {
            for i in 0..bar_count {
                let v = col.get(i).copied().unwrap_or(0.0);
                raw.extend_from_slice(&v.to_le_bytes());
            }
        }
        let raw_len_u32 =
            u32::try_from(raw.len()).map_err(|_| WasmSandboxError::AllocationFailed {
                requested_bytes: raw.len(),
            })?;
        let data_ptr = alloc_guest(store, alloc_fn, raw_len_u32, raw.len())?;
        memory
            .write(&mut *store, data_ptr as usize, &raw)
            .map_err(|_| WasmSandboxError::MemoryAccessOutOfBounds)?;
        let slot_u32 = u32::try_from(slot).unwrap_or(0);
        set_liq_fn
            .call(
                &mut *store,
                (slot_u32, name_ptr, name_len_u32, data_ptr, count_u32),
            )
            .map_err(|err| classify_wasmi_error(&err, false))?;
    }
    Ok(())
}

fn apply_wasm_viewport(
    instance: wasmi::Instance,
    store: &mut Store<SandboxStoreState>,
    viewport: Option<(usize, usize)>,
    bar_count: usize,
) -> Result<(), WasmSandboxError> {
    let Ok(set_vp_fn) =
        instance.get_typed_func::<(u32, u32), ()>(&*store, WASM_EXPORT_SET_VIEWPORT)
    else {
        return Ok(());
    };
    let (left, right) = viewport.unwrap_or((0, bar_count.saturating_sub(1)));
    let left_u32 = u32::try_from(left).unwrap_or(0);
    let right_u32 = u32::try_from(right).unwrap_or(u32::MAX);
    set_vp_fn
        .call(&mut *store, (left_u32, right_u32))
        .map_err(|err| classify_wasmi_error(&err, false))
}

fn read_wasm_scene_buffer(
    instance: wasmi::Instance,
    store: &mut Store<SandboxStoreState>,
    memory: wasmi::Memory,
) -> Result<Vec<u8>, WasmSandboxError> {
    let (Ok(ptr_fn), Ok(len_fn)) = (
        instance.get_typed_func::<(), u32>(&*store, WASM_EXPORT_SCENE_PTR),
        instance.get_typed_func::<(), u32>(&*store, WASM_EXPORT_SCENE_LEN),
    ) else {
        return Ok(Vec::new());
    };
    let len = len_fn
        .call(&mut *store, ())
        .map_err(|err| classify_wasmi_error(&err, false))? as usize;
    if len == 0 {
        return Ok(Vec::new());
    }
    let clamped_len = len.min(MAX_WASM_SCENE_BYTES);
    let ptr = ptr_fn
        .call(&mut *store, ())
        .map_err(|err| classify_wasmi_error(&err, false))? as usize;
    let mut bytes = vec![0_u8; clamped_len];
    memory
        .read(&*store, ptr, &mut bytes)
        .map_err(|_| WasmSandboxError::MemoryAccessOutOfBounds)?;
    Ok(bytes)
}

fn resolve_visible_bar_range(
    timestamps: &[i64],
    visible_start_ns: Option<i64>,
    visible_end_ns: Option<i64>,
) -> Option<(usize, usize)> {
    if timestamps.is_empty() {
        return None;
    }
    let last = timestamps.len() - 1;
    let left = visible_start_ns
        .map_or(0, |ts| timestamps.partition_point(|&t| t < ts))
        .min(last);
    let right = visible_end_ns
        .map_or(last, |ts| {
            timestamps.partition_point(|&t| t <= ts).saturating_sub(1)
        })
        .min(last)
        .max(left);
    Some((left, right))
}

fn estimate_bar_step_ns(timestamps: &[i64]) -> i64 {
    if timestamps.len() < 2 {
        return 60_000_000_000;
    }
    let mut deltas = [0_i64; 9];
    let mut count = 0usize;
    let start = timestamps.len().saturating_sub(10);
    for i in (start + 1)..timestamps.len() {
        let d = timestamps[i].saturating_sub(timestamps[i - 1]);
        if d > 0 {
            deltas[count] = d;
            count += 1;
        }
    }
    if count == 0 {
        return 60_000_000_000;
    }
    deltas[..count].sort_unstable();
    deltas[count / 2].max(1_000_000_000)
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]
fn bar_coord_to_unix_nanos(timestamps: &[i64], step_ns: i64, bar_coord: f64) -> Option<i64> {
    if timestamps.is_empty() || !bar_coord.is_finite() {
        return None;
    }
    let last_idx = timestamps.len() - 1;
    if bar_coord <= 0.0 {
        let offset = (bar_coord * (step_ns as f64)).round();
        return offset
            .is_finite()
            .then_some(timestamps[0].saturating_add(offset as i64));
    }
    let last_f = last_idx as f64;
    if bar_coord >= last_f {
        let offset = ((bar_coord - last_f) * (step_ns as f64)).round();
        return offset
            .is_finite()
            .then_some(timestamps[last_idx].saturating_add(offset as i64));
    }
    let idx = bar_coord.floor() as usize;
    let frac = bar_coord - (idx as f64);
    let t0 = timestamps[idx];
    let t1 = timestamps[(idx + 1).min(last_idx)];
    let delta = ((t1.saturating_sub(t0) as f64) * frac).round();
    delta.is_finite().then_some(t0.saturating_add(delta as i64))
}

const fn unpack_study_color(rgba: u32) -> StudyColor {
    let [r, g, b, a] = rgba.to_be_bytes();
    StudyColor::rgba(r, g, b, a)
}

const fn decode_horizontal_anchor(code: u8) -> StudyHorizontalAnchor {
    match code {
        1 => StudyHorizontalAnchor::LeftEdgePx,
        2 => StudyHorizontalAnchor::RightEdgePx,
        _ => StudyHorizontalAnchor::Time,
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
fn decode_scene_x_coord(
    timestamps: &[i64],
    step_ns: i64,
    anchor: StudyHorizontalAnchor,
    raw_x: f64,
) -> Option<i64> {
    if !raw_x.is_finite() {
        return None;
    }
    match anchor {
        StudyHorizontalAnchor::Time => bar_coord_to_unix_nanos(timestamps, step_ns, raw_x),
        StudyHorizontalAnchor::LeftEdgePx | StudyHorizontalAnchor::RightEdgePx => {
            let scaled = (raw_x * STUDY_EDGE_PX_SCALE).round();
            if !scaled.is_finite() || scaled.abs() > (MAXIMUM_STUDY_EDGE_MILLIPX as f64) {
                return None;
            }
            Some(scaled as i64)
        }
    }
}

const fn decode_line_style(code: u8) -> StudyLineStyle {
    match code {
        1 => StudyLineStyle::Dashed,
        2 => StudyLineStyle::Dotted,
        _ => StudyLineStyle::Solid,
    }
}

const fn decode_line_extend(code: u8) -> StudyLineExtend {
    match code {
        1 => StudyLineExtend::Right,
        2 => StudyLineExtend::Left,
        3 => StudyLineExtend::Both,
        _ => StudyLineExtend::None,
    }
}

const fn decode_label_style(code: u8) -> StudyLabelStyle {
    match code {
        1 => StudyLabelStyle::LabelDown,
        2 => StudyLabelStyle::LabelLeft,
        3 => StudyLabelStyle::LabelRight,
        4 => StudyLabelStyle::TextOnly,
        5 => StudyLabelStyle::Circle,
        6 => StudyLabelStyle::TriangleUp,
        7 => StudyLabelStyle::TriangleDown,
        8 => StudyLabelStyle::ArrowUp,
        9 => StudyLabelStyle::ArrowDown,
        10 => StudyLabelStyle::Cross,
        11 => StudyLabelStyle::Diamond,
        12 => StudyLabelStyle::Square,
        13 => StudyLabelStyle::Flag,
        _ => StudyLabelStyle::LabelUp,
    }
}

const fn decode_table_position(code: u8) -> StudyTablePosition {
    match code {
        0 => StudyTablePosition::TopLeft,
        1 => StudyTablePosition::TopCenter,
        2 => StudyTablePosition::TopRight,
        3 => StudyTablePosition::MiddleLeft,
        4 => StudyTablePosition::MiddleCenter,
        5 => StudyTablePosition::MiddleRight,
        6 => StudyTablePosition::BottomLeft,
        7 => StudyTablePosition::BottomCenter,
        _ => StudyTablePosition::BottomRight,
    }
}

const fn decode_text_align(code: u8) -> StudyTextAlign {
    match code {
        1 => StudyTextAlign::Center,
        2 => StudyTextAlign::Right,
        _ => StudyTextAlign::Left,
    }
}

const fn decode_text_valign(code: u8) -> StudyTextVAlign {
    match code {
        0 => StudyTextVAlign::Top,
        2 => StudyTextVAlign::Bottom,
        _ => StudyTextVAlign::Middle,
    }
}

const fn decode_text_size(code: u8) -> StudyTextSize {
    match code {
        0 => StudyTextSize::Tiny,
        1 => StudyTextSize::Small,
        3 => StudyTextSize::Large,
        4 => StudyTextSize::Huge,
        _ => StudyTextSize::Normal,
    }
}

fn decode_text_overflow(code: u8) -> StudyTextOverflow {
    match code {
        1 => StudyTextOverflow::Clip,
        2 => StudyTextOverflow::Hide,
        _ => StudyTextOverflow::Visible,
    }
}

struct SceneCursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> SceneCursor<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(n)?;
        let slice = self.bytes.get(self.pos..end)?;
        self.pos = end;
        Some(slice)
    }

    fn u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }

    fn u16(&mut self) -> Option<u16> {
        let b: [u8; 2] = self.take(2)?.try_into().ok()?;
        Some(u16::from_le_bytes(b))
    }

    fn u32(&mut self) -> Option<u32> {
        let b: [u8; 4] = self.take(4)?.try_into().ok()?;
        Some(u32::from_le_bytes(b))
    }

    fn u64(&mut self) -> Option<u64> {
        let b: [u8; 8] = self.take(8)?.try_into().ok()?;
        Some(u64::from_le_bytes(b))
    }

    fn f64(&mut self) -> Option<f64> {
        let b: [u8; 8] = self.take(8)?.try_into().ok()?;
        Some(f64::from_le_bytes(b))
    }

    fn text(&mut self) -> Option<String> {
        let len = usize::from(self.u16()?).min(MAXIMUM_STUDY_SCENE_TEXT_BYTES);
        let raw = self.take(len)?;
        Some(String::from_utf8_lossy(raw).into_owned())
    }
}

struct DecodedWasmScene {
    objects: Vec<StudySceneObject>,
    /// Optional stable key hash per object in `objects` (matching length or `None` for positional).
    object_keys: Vec<Option<u64>>,
    /// Explicit key deletions requested via `OP_DELETE_KEYED`.
    deleted_keys: Vec<u64>,
    /// `(first_line_object_index, second_line_object_index, fill_color)` resolved after inserting lines.
    line_fills: Vec<(usize, usize, StudyColor)>,
    bar_colors: Vec<(usize, StudyColor)>,
    bg_colors: Vec<(usize, StudyColor)>,
    /// `(output_index, local_bar_index, color)` per-bar dynamic plot color overrides.
    plot_colors: Vec<(usize, usize, StudyColor)>,
    /// `(fill_index, local_bar_index, color)` per-bar fill-between-plots color overrides.
    fill_bar_colors: Vec<(usize, usize, StudyColor)>,
    /// `(local_bar_index, as_bars, candle)` custom OHLC candles/bars.
    candles: Vec<(usize, bool, StudyCandleBar)>,
    alerts: Vec<StudyAlertEvent>,
    logs: Vec<WasmStudyLogEntry>,
    strategy_report: Option<crate::strategy::StrategyReport>,
}

fn push_scene_object(
    objects: &mut Vec<StudySceneObject>,
    object_keys: &mut Vec<Option<u64>>,
    pending_key: &mut Option<u64>,
    obj: StudySceneObject,
) {
    let key = pending_key.take();
    if objects.len() < MAXIMUM_STUDY_SCENE_OBJECTS {
        objects.push(obj);
        object_keys.push(key);
    }
}

fn decode_box_ex_cmd(
    cursor: &mut SceneCursor<'_>,
    timestamps: &[i64],
    step_ns: i64,
    objects: &mut Vec<StudySceneObject>,
    object_keys: &mut Vec<Option<u64>>,
    pending_key: &mut Option<u64>,
    pending_anchor: &mut StudyHorizontalAnchor,
) -> bool {
    let x_anchor = std::mem::take(pending_anchor);
    let (
        Some(x1),
        Some(top),
        Some(x2),
        Some(bot),
        Some(border),
        Some(fill),
        Some(bw),
        Some(bstyle),
        Some(text_rgba),
        Some(text),
    ) = (
        cursor.f64(),
        cursor.f64(),
        cursor.f64(),
        cursor.f64(),
        cursor.u32(),
        cursor.u32(),
        cursor.u8(),
        cursor.u8(),
        cursor.u32(),
        cursor.text(),
    )
    else {
        *pending_key = None;
        return false;
    };
    if top.is_finite()
        && bot.is_finite()
        && let (Some(t1), Some(t2)) = (
            decode_scene_x_coord(timestamps, step_ns, x_anchor, x1),
            decode_scene_x_coord(timestamps, step_ns, x_anchor, x2),
        )
    {
        let has_text = !text.is_empty();
        push_scene_object(
            objects,
            object_keys,
            pending_key,
            StudySceneObject::Box(StudyBoxObject {
                top_left: StudyPoint::new(t1, top),
                bottom_right: StudyPoint::new(t2, bot),
                border_color: unpack_study_color(border),
                border_width: bw,
                border_style: decode_line_style(bstyle),
                extend: StudyLineExtend::None,
                fill_color: ((fill & 0xFF) != 0).then(|| unpack_study_color(fill)),
                text: has_text.then_some(text),
                text_color: (has_text && (text_rgba & 0xFF) != 0)
                    .then(|| unpack_study_color(text_rgba)),
                text_halign: StudyTextAlign::Center,
                text_valign: StudyTextVAlign::Middle,
                text_size: StudyTextSize::Normal,
                text_overflow: StudyTextOverflow::Visible,
                text_padding_millipx: 4_000,
                text_auto_contrast: false,
                x_anchor,
            }),
        );
    } else {
        *pending_key = None;
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn decode_box_v2_cmd(
    cursor: &mut SceneCursor<'_>,
    timestamps: &[i64],
    step_ns: i64,
    objects: &mut Vec<StudySceneObject>,
    object_keys: &mut Vec<Option<u64>>,
    pending_key: &mut Option<u64>,
    pending_anchor: &mut StudyHorizontalAnchor,
    pending_text_ctrl: &mut Option<(StudyTextOverflow, i32, bool)>,
) -> bool {
    let x_anchor = std::mem::take(pending_anchor);
    let (text_overflow, text_padding_millipx, text_auto_contrast) = pending_text_ctrl
        .take()
        .unwrap_or((StudyTextOverflow::Visible, 4_000, false));
    let (
        Some(x1),
        Some(top),
        Some(x2),
        Some(bot),
        Some(border),
        Some(fill),
        Some(bw),
        Some(bstyle),
        Some(extend),
        Some(text_rgba),
        Some(halign),
        Some(valign),
        Some(tsize),
        Some(text),
    ) = (
        cursor.f64(),
        cursor.f64(),
        cursor.f64(),
        cursor.f64(),
        cursor.u32(),
        cursor.u32(),
        cursor.u8(),
        cursor.u8(),
        cursor.u8(),
        cursor.u32(),
        cursor.u8(),
        cursor.u8(),
        cursor.u8(),
        cursor.text(),
    )
    else {
        *pending_key = None;
        return false;
    };
    if top.is_finite()
        && bot.is_finite()
        && let (Some(t1), Some(t2)) = (
            decode_scene_x_coord(timestamps, step_ns, x_anchor, x1),
            decode_scene_x_coord(timestamps, step_ns, x_anchor, x2),
        )
    {
        let has_text = !text.is_empty();
        push_scene_object(
            objects,
            object_keys,
            pending_key,
            StudySceneObject::Box(StudyBoxObject {
                top_left: StudyPoint::new(t1, top),
                bottom_right: StudyPoint::new(t2, bot),
                border_color: unpack_study_color(border),
                border_width: bw,
                border_style: decode_line_style(bstyle),
                extend: decode_line_extend(extend),
                fill_color: ((fill & 0xFF) != 0).then(|| unpack_study_color(fill)),
                text: has_text.then_some(text),
                text_color: (has_text && (text_rgba & 0xFF) != 0)
                    .then(|| unpack_study_color(text_rgba)),
                text_halign: decode_text_align(halign),
                text_valign: decode_text_valign(valign),
                text_size: decode_text_size(tsize),
                text_overflow,
                text_padding_millipx,
                text_auto_contrast,
                x_anchor,
            }),
        );
    } else {
        *pending_key = None;
    }
    true
}

fn decode_plot_shape_cmd(
    cursor: &mut SceneCursor<'_>,
    bars: &StudySandboxColumnarBars,
    objects: &mut Vec<StudySceneObject>,
    object_keys: &mut Vec<Option<u64>>,
    pending_key: &mut Option<u64>,
    v2: bool,
) -> bool {
    let (Some(bar_idx), Some(location), Some(explicit_price), Some(shape)) =
        (cursor.u32(), cursor.u8(), cursor.f64(), cursor.u8())
    else {
        *pending_key = None;
        return false;
    };
    let size = if v2 {
        let Some(sz) = cursor.u8() else {
            *pending_key = None;
            return false;
        };
        decode_text_size(sz)
    } else {
        StudyTextSize::Normal
    };
    let (Some(color), Some(text_color), Some(text)) = (cursor.u32(), cursor.u32(), cursor.text())
    else {
        *pending_key = None;
        return false;
    };
    let idx = bar_idx as usize;
    if let Some(&ts) = bars.timestamps_unix_nanos.get(idx) {
        let price = match location {
            0 => bars
                .high
                .get(idx)
                .and_then(|&h| fixed_point_to_f64(h, bars.price_scale)),
            1 => bars
                .low
                .get(idx)
                .and_then(|&l| fixed_point_to_f64(l, bars.price_scale)),
            _ => explicit_price.is_finite().then_some(explicit_price),
        };
        if let Some(y) = price {
            push_scene_object(
                objects,
                object_keys,
                pending_key,
                StudySceneObject::Label(StudyLabelObject {
                    point: StudyPoint::new(ts, y),
                    text,
                    style: decode_label_style(shape),
                    size,
                    color: unpack_study_color(color),
                    text_color: unpack_study_color(text_color),
                    x_anchor: StudyHorizontalAnchor::Time,
                }),
            );
            return true;
        }
    }
    *pending_key = None;
    true
}

const fn decode_alert_frequency(code: u8) -> StudyAlertFrequency {
    match code {
        1 => StudyAlertFrequency::OncePerBarClose,
        2 => StudyAlertFrequency::EveryTick,
        _ => StudyAlertFrequency::OncePerBar,
    }
}

const fn decode_log_level(code: u8) -> WasmStudyLogLevel {
    match code {
        1 => WasmStudyLogLevel::Warn,
        2 => WasmStudyLogLevel::Error,
        _ => WasmStudyLogLevel::Info,
    }
}

fn decode_alert_cmd(
    cursor: &mut SceneCursor<'_>,
    timestamps: &[i64],
    alerts: &mut Vec<StudyAlertEvent>,
) -> bool {
    let (Some(bar_idx), Some(freq_code), Some(cond_id), Some(message)) =
        (cursor.u32(), cursor.u8(), cursor.text(), cursor.text())
    else {
        return false;
    };
    if alerts.len() < MAXIMUM_STUDY_ALERTS_PER_WAVE
        && let Some(&ts) = timestamps.get(bar_idx as usize)
    {
        let trimmed_id = cond_id.trim();
        if !trimmed_id.is_empty() && trimmed_id.len() <= MAXIMUM_STUDY_IDENTIFIER_BYTES {
            let mut msg = message;
            if msg.len() > MAXIMUM_STUDY_ALERT_MESSAGE_BYTES {
                let mut end = MAXIMUM_STUDY_ALERT_MESSAGE_BYTES;
                while end > 0 && !msg.is_char_boundary(end) {
                    end -= 1;
                }
                msg.truncate(end);
            }
            alerts.push(StudyAlertEvent {
                condition_id: trimmed_id.to_string(),
                message: msg,
                bar_timestamp_unix_nanos: ts,
                frequency: decode_alert_frequency(freq_code),
            });
        }
    }
    true
}

fn decode_log_cmd(cursor: &mut SceneCursor<'_>, logs: &mut Vec<WasmStudyLogEntry>) -> bool {
    let (Some(level_code), Some(mut message)) = (cursor.u8(), cursor.text()) else {
        return false;
    };
    if logs.len() < MAX_WASM_LOGS_PER_WAVE {
        if message.len() > MAX_WASM_LOG_MESSAGE_BYTES {
            let mut end = MAX_WASM_LOG_MESSAGE_BYTES;
            while end > 0 && !message.is_char_boundary(end) {
                end -= 1;
            }
            message.truncate(end);
        }
        logs.push(WasmStudyLogEntry {
            level: decode_log_level(level_code),
            message,
        });
    }
    true
}

fn decode_box_cmd(
    cursor: &mut SceneCursor<'_>,
    timestamps: &[i64],
    step_ns: i64,
    objects: &mut Vec<StudySceneObject>,
    object_keys: &mut Vec<Option<u64>>,
    pending_key: &mut Option<u64>,
    pending_anchor: &mut StudyHorizontalAnchor,
) -> bool {
    let x_anchor = std::mem::take(pending_anchor);
    let (Some(x1), Some(top), Some(x2), Some(bot), Some(border), Some(fill), Some(bw)) = (
        cursor.f64(),
        cursor.f64(),
        cursor.f64(),
        cursor.f64(),
        cursor.u32(),
        cursor.u32(),
        cursor.u8(),
    ) else {
        *pending_key = None;
        return false;
    };
    if top.is_finite()
        && bot.is_finite()
        && let (Some(t1), Some(t2)) = (
            decode_scene_x_coord(timestamps, step_ns, x_anchor, x1),
            decode_scene_x_coord(timestamps, step_ns, x_anchor, x2),
        )
    {
        push_scene_object(
            objects,
            object_keys,
            pending_key,
            StudySceneObject::Box(StudyBoxObject {
                top_left: StudyPoint::new(t1, top),
                bottom_right: StudyPoint::new(t2, bot),
                border_color: unpack_study_color(border),
                border_width: bw,
                border_style: StudyLineStyle::Solid,
                extend: StudyLineExtend::None,
                fill_color: ((fill & 0xFF) != 0).then(|| unpack_study_color(fill)),
                text: None,
                text_color: None,
                text_halign: StudyTextAlign::Center,
                text_valign: StudyTextVAlign::Middle,
                text_size: StudyTextSize::Normal,
                text_overflow: StudyTextOverflow::Visible,
                text_padding_millipx: 4_000,
                text_auto_contrast: false,
                x_anchor,
            }),
        );
    } else {
        *pending_key = None;
    }
    true
}

fn decode_line_cmd(
    cursor: &mut SceneCursor<'_>,
    timestamps: &[i64],
    step_ns: i64,
    objects: &mut Vec<StudySceneObject>,
    object_keys: &mut Vec<Option<u64>>,
    pending_key: &mut Option<u64>,
    pending_anchor: &mut StudyHorizontalAnchor,
) -> bool {
    let x_anchor = std::mem::take(pending_anchor);
    let (
        Some(x1),
        Some(y1),
        Some(x2),
        Some(y2),
        Some(color),
        Some(width),
        Some(style),
        Some(extend),
    ) = (
        cursor.f64(),
        cursor.f64(),
        cursor.f64(),
        cursor.f64(),
        cursor.u32(),
        cursor.u8(),
        cursor.u8(),
        cursor.u8(),
    )
    else {
        *pending_key = None;
        return false;
    };
    if y1.is_finite()
        && y2.is_finite()
        && let (Some(t1), Some(t2)) = (
            decode_scene_x_coord(timestamps, step_ns, x_anchor, x1),
            decode_scene_x_coord(timestamps, step_ns, x_anchor, x2),
        )
    {
        push_scene_object(
            objects,
            object_keys,
            pending_key,
            StudySceneObject::Line(StudyLineObject {
                start: StudyPoint::new(t1, y1),
                end: StudyPoint::new(t2, y2),
                color: unpack_study_color(color),
                width: width.max(1),
                style: decode_line_style(style),
                extend: decode_line_extend(extend),
                x_anchor,
            }),
        );
    } else {
        *pending_key = None;
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn decode_polyline_cmd(
    cursor: &mut SceneCursor<'_>,
    timestamps: &[i64],
    step_ns: i64,
    objects: &mut Vec<StudySceneObject>,
    object_keys: &mut Vec<Option<u64>>,
    pending_key: &mut Option<u64>,
    pending_anchor: &mut StudyHorizontalAnchor,
    pending_poly_fill: &mut Option<StudyColor>,
) -> bool {
    let x_anchor = std::mem::take(pending_anchor);
    let fill_color = pending_poly_fill.take();
    let (Some(count), Some(color), Some(width), Some(closed)) =
        (cursor.u16(), cursor.u32(), cursor.u8(), cursor.u8())
    else {
        *pending_key = None;
        return false;
    };
    let count = usize::from(count).min(MAXIMUM_STUDY_POLYLINE_POINTS);
    let mut pts = Vec::with_capacity(count);
    for _ in 0..count {
        let (Some(x), Some(y)) = (cursor.f64(), cursor.f64()) else {
            *pending_key = None;
            return false;
        };
        if y.is_finite()
            && let Some(t) = decode_scene_x_coord(timestamps, step_ns, x_anchor, x)
        {
            pts.push(StudyPoint::new(t, y));
        }
    }
    if pts.len() >= 2 {
        push_scene_object(
            objects,
            object_keys,
            pending_key,
            StudySceneObject::Polyline(StudyPolylineObject {
                points: pts,
                color: unpack_study_color(color),
                width: width.max(1),
                style: StudyLineStyle::Solid,
                fill_color,
                closed: closed != 0,
                x_anchor,
            }),
        );
    } else {
        *pending_key = None;
    }
    true
}

fn decode_circle_cmd(
    cursor: &mut SceneCursor<'_>,
    timestamps: &[i64],
    step_ns: i64,
    objects: &mut Vec<StudySceneObject>,
    object_keys: &mut Vec<Option<u64>>,
    pending_key: &mut Option<u64>,
    pending_anchor: &mut StudyHorizontalAnchor,
) -> bool {
    let x_anchor = std::mem::take(pending_anchor);
    let (
        Some(x),
        Some(y),
        Some(radius_px),
        Some(horizontal_offset_px),
        Some(vertical_offset_px),
        Some(start_angle_rad),
        Some(sweep_angle_rad),
        Some(has_fill),
        Some(fill_rgba),
        Some(has_border),
        Some(border_rgba),
        Some(border_width),
        Some(text),
        Some(text_size_code),
        Some(has_text_color),
        Some(text_rgba),
        Some(text_overflow_code),
        Some(text_auto_contrast),
    ) = (
        cursor.f64(),
        cursor.f64(),
        cursor.f64(),
        cursor.f64(),
        cursor.f64(),
        cursor.f64(),
        cursor.f64(),
        cursor.u8(),
        cursor.u32(),
        cursor.u8(),
        cursor.u32(),
        cursor.u8(),
        cursor.text(),
        cursor.u8(),
        cursor.u8(),
        cursor.u32(),
        cursor.u8(),
        cursor.u8(),
    )
    else {
        *pending_key = None;
        return false;
    };
    let Some(x_coord) = decode_scene_x_coord(timestamps, step_ns, x_anchor, x) else {
        *pending_key = None;
        return true;
    };
    if !y.is_finite()
        || !radius_px.is_finite()
        || radius_px < 0.0
        || !horizontal_offset_px.is_finite()
        || !vertical_offset_px.is_finite()
        || !start_angle_rad.is_finite()
        || !sweep_angle_rad.is_finite()
    {
        *pending_key = None;
        return true;
    }
    let trimmed_text = if text.is_empty() {
        None
    } else {
        let mut t = text;
        if t.len() > MAXIMUM_STUDY_SCENE_TEXT_BYTES {
            let mut end = MAXIMUM_STUDY_SCENE_TEXT_BYTES;
            while end > 0 && !t.is_char_boundary(end) {
                end -= 1;
            }
            t.truncate(end);
        }
        Some(t)
    };
    push_scene_object(
        objects,
        object_keys,
        pending_key,
        StudySceneObject::Circle(crate::StudyCircleObject {
            center: StudyPoint::new(x_coord, y),
            radius_px: radius_px.min(256.0),
            dx_px: horizontal_offset_px,
            dy_px: vertical_offset_px,
            start_angle_rad,
            sweep_angle_rad,
            fill_color: (has_fill != 0).then(|| unpack_study_color(fill_rgba)),
            border_color: (has_border != 0).then(|| unpack_study_color(border_rgba)),
            border_width,
            text: trimmed_text,
            text_color: (has_text_color != 0).then(|| unpack_study_color(text_rgba)),
            text_size: decode_text_size(text_size_code),
            x_anchor,
            text_overflow: decode_text_overflow(text_overflow_code),
            text_auto_contrast: text_auto_contrast != 0,
        }),
    );
    true
}

#[allow(clippy::too_many_arguments)]
fn decode_label_cmd(
    cursor: &mut SceneCursor<'_>,
    timestamps: &[i64],
    step_ns: i64,
    objects: &mut Vec<StudySceneObject>,
    object_keys: &mut Vec<Option<u64>>,
    pending_key: &mut Option<u64>,
    pending_anchor: &mut StudyHorizontalAnchor,
    v2: bool,
) -> bool {
    let x_anchor = std::mem::take(pending_anchor);
    let (Some(x), Some(y), Some(bg), Some(fg), Some(style)) = (
        cursor.f64(),
        cursor.f64(),
        cursor.u32(),
        cursor.u32(),
        cursor.u8(),
    ) else {
        *pending_key = None;
        return false;
    };
    let size = if v2 {
        let Some(sz) = cursor.u8() else {
            *pending_key = None;
            return false;
        };
        decode_text_size(sz)
    } else {
        StudyTextSize::Normal
    };
    let Some(text) = cursor.text() else {
        *pending_key = None;
        return false;
    };
    if y.is_finite()
        && let Some(t) = decode_scene_x_coord(timestamps, step_ns, x_anchor, x)
    {
        push_scene_object(
            objects,
            object_keys,
            pending_key,
            StudySceneObject::Label(StudyLabelObject {
                point: StudyPoint::new(t, y),
                text,
                style: decode_label_style(style),
                size,
                color: unpack_study_color(bg),
                text_color: unpack_study_color(fg),
                x_anchor,
            }),
        );
    } else {
        *pending_key = None;
    }
    true
}

fn decode_table_cell_cmd(
    cursor: &mut SceneCursor<'_>,
    tables: &mut BTreeMap<(u8, u16, u16), StudyTableObject>,
    v2: bool,
) -> bool {
    let (Some(pos), Some(cols), Some(rows), Some(col), Some(row), Some(fg), Some(bg), Some(align)) = (
        cursor.u8(),
        cursor.u16(),
        cursor.u16(),
        cursor.u16(),
        cursor.u16(),
        cursor.u32(),
        cursor.u32(),
        cursor.u8(),
    ) else {
        return false;
    };
    let (text_size, bold, colspan, rowspan) = if v2 {
        let (Some(ts), Some(bd), Some(cs), Some(rs)) =
            (cursor.u8(), cursor.u8(), cursor.u16(), cursor.u16())
        else {
            return false;
        };
        (decode_text_size(ts), bd != 0, cs.max(1), rs.max(1))
    } else {
        (StudyTextSize::Small, false, 1, 1)
    };
    let Some(text) = cursor.text() else {
        return false;
    };
    if cols > 0 && rows > 0 && col < cols && row < rows {
        let entry = tables
            .entry((pos, cols, rows))
            .or_insert_with(|| StudyTableObject {
                position: decode_table_position(pos),
                columns: cols,
                rows,
                border_color: Some(StudyColor::rgba(148, 163, 184, 72)),
                border_width: 1,
                cells: BTreeMap::new(),
            });
        if entry.cells.len() < MAXIMUM_STUDY_TABLE_CELLS {
            entry.cells.insert(
                (col, row),
                StudyTableCell {
                    text,
                    text_color: ((fg & 0xFF) != 0).then(|| unpack_study_color(fg)),
                    background_color: ((bg & 0xFF) != 0).then(|| unpack_study_color(bg)),
                    align: decode_text_align(align),
                    text_size,
                    bold,
                    colspan,
                    rowspan,
                },
            );
        }
    }
    true
}

/// Decodes semantic `StudyBoxObject` entries from a raw WASM scene command buffer.
#[must_use]
pub fn decode_scene_boxes(bytes: &[u8], bars: &StudySandboxColumnarBars) -> Vec<StudyBoxObject> {
    decode_wasm_scene_commands_with_config(bytes, bars, crate::strategy::StrategyConfig::default())
        .objects
        .into_iter()
        .filter_map(|obj| match obj {
            StudySceneObject::Box(bx) => Some(bx),
            _ => None,
        })
        .collect()
}

/// Decodes all semantic `StudySceneObject` entries from a raw WASM scene command buffer.
#[must_use]
pub fn decode_scene_objects(
    bytes: &[u8],
    bars: &StudySandboxColumnarBars,
) -> Vec<StudySceneObject> {
    decode_wasm_scene_commands_with_config(bytes, bars, crate::strategy::StrategyConfig::default())
        .objects
}

#[allow(clippy::too_many_lines)]
fn decode_wasm_scene_commands_with_config(
    bytes: &[u8],
    bars: &StudySandboxColumnarBars,
    strategy_config: crate::strategy::StrategyConfig,
) -> DecodedWasmScene {
    let timestamps = &bars.timestamps_unix_nanos;
    let step_ns = estimate_bar_step_ns(timestamps);
    let mut cursor = SceneCursor { bytes, pos: 0 };
    let mut objects: Vec<StudySceneObject> = Vec::new();
    let mut object_keys: Vec<Option<u64>> = Vec::new();
    let mut pending_key: Option<u64> = None;
    let mut pending_anchor = StudyHorizontalAnchor::Time;
    let mut pending_box_text_ctrl: Option<(StudyTextOverflow, i32, bool)> = None;
    let mut pending_poly_fill: Option<StudyColor> = None;
    let mut deleted_keys: Vec<u64> = Vec::new();
    let mut line_obj_indices: Vec<usize> = Vec::new();
    let mut line_fills: Vec<(usize, usize, StudyColor)> = Vec::new();
    let mut tables: BTreeMap<(u8, u16, u16), StudyTableObject> = BTreeMap::new();
    let mut bar_colors: Vec<(usize, StudyColor)> = Vec::new();
    let mut bg_colors: Vec<(usize, StudyColor)> = Vec::new();
    let mut plot_colors: Vec<(usize, usize, StudyColor)> = Vec::new();
    let mut fill_bar_colors: Vec<(usize, usize, StudyColor)> = Vec::new();
    let mut candles: Vec<(usize, bool, StudyCandleBar)> = Vec::new();
    let mut alerts: Vec<StudyAlertEvent> = Vec::new();
    let mut logs: Vec<WasmStudyLogEntry> = Vec::new();
    let mut strategy_commands: Vec<crate::strategy::StrategyCommand> = Vec::new();
    let mut commands_truncated = false;

    while let Some(op) = cursor.u8() {
        let ok = match op {
            OP_KEYED_PREFIX => {
                if let Some(k) = cursor.u64() {
                    pending_key = Some(k);
                    true
                } else {
                    false
                }
            }
            OP_ANCHOR_PREFIX => {
                if let Some(code) = cursor.u8() {
                    pending_anchor = decode_horizontal_anchor(code);
                    true
                } else {
                    false
                }
            }
            OP_BOX_TEXT_CTRL_PREFIX => {
                if let (Some(overflow), Some(padding), Some(auto_contrast)) =
                    (cursor.u8(), cursor.u32(), cursor.u8())
                {
                    pending_box_text_ctrl = Some((
                        decode_text_overflow(overflow),
                        padding.cast_signed().max(0),
                        auto_contrast != 0,
                    ));
                    true
                } else {
                    false
                }
            }
            OP_POLYLINE_FILL_PREFIX => {
                if let Some(rgba) = cursor.u32() {
                    pending_poly_fill = Some(unpack_study_color(rgba));
                    true
                } else {
                    false
                }
            }
            OP_DELETE_KEYED => {
                pending_anchor = StudyHorizontalAnchor::Time;
                pending_box_text_ctrl = None;
                pending_poly_fill = None;
                if let Some(k) = cursor.u64() {
                    deleted_keys.push(k);
                    true
                } else {
                    false
                }
            }
            OP_BOX => {
                pending_box_text_ctrl = None;
                decode_box_cmd(
                    &mut cursor,
                    timestamps,
                    step_ns,
                    &mut objects,
                    &mut object_keys,
                    &mut pending_key,
                    &mut pending_anchor,
                )
            }
            OP_BOX_EX => {
                pending_box_text_ctrl = None;
                decode_box_ex_cmd(
                    &mut cursor,
                    timestamps,
                    step_ns,
                    &mut objects,
                    &mut object_keys,
                    &mut pending_key,
                    &mut pending_anchor,
                )
            }
            OP_BOX_V2 => decode_box_v2_cmd(
                &mut cursor,
                timestamps,
                step_ns,
                &mut objects,
                &mut object_keys,
                &mut pending_key,
                &mut pending_anchor,
                &mut pending_box_text_ctrl,
            ),
            OP_LINE => {
                let prev_len = objects.len();
                let res = decode_line_cmd(
                    &mut cursor,
                    timestamps,
                    step_ns,
                    &mut objects,
                    &mut object_keys,
                    &mut pending_key,
                    &mut pending_anchor,
                );
                if res && objects.len() > prev_len {
                    line_obj_indices.push(prev_len);
                }
                res
            }
            OP_LINE_FILL => {
                pending_anchor = StudyHorizontalAnchor::Time;
                match (cursor.u32(), cursor.u32(), cursor.u32()) {
                    (Some(a), Some(b), Some(color)) => {
                        if let (Some(&idx_a), Some(&idx_b)) = (
                            line_obj_indices.get(a as usize),
                            line_obj_indices.get(b as usize),
                        ) && idx_a != idx_b
                        {
                            line_fills.push((idx_a, idx_b, unpack_study_color(color)));
                        }
                        true
                    }
                    _ => false,
                }
            }
            OP_POLYLINE => decode_polyline_cmd(
                &mut cursor,
                timestamps,
                step_ns,
                &mut objects,
                &mut object_keys,
                &mut pending_key,
                &mut pending_anchor,
                &mut pending_poly_fill,
            ),
            OP_CIRCLE_V1 => decode_circle_cmd(
                &mut cursor,
                timestamps,
                step_ns,
                &mut objects,
                &mut object_keys,
                &mut pending_key,
                &mut pending_anchor,
            ),
            OP_LABEL => decode_label_cmd(
                &mut cursor,
                timestamps,
                step_ns,
                &mut objects,
                &mut object_keys,
                &mut pending_key,
                &mut pending_anchor,
                false,
            ),
            OP_LABEL_V2 => decode_label_cmd(
                &mut cursor,
                timestamps,
                step_ns,
                &mut objects,
                &mut object_keys,
                &mut pending_key,
                &mut pending_anchor,
                true,
            ),
            OP_PLOT_SHAPE => decode_plot_shape_cmd(
                &mut cursor,
                bars,
                &mut objects,
                &mut object_keys,
                &mut pending_key,
                false,
            ),
            OP_PLOT_SHAPE_V2 => decode_plot_shape_cmd(
                &mut cursor,
                bars,
                &mut objects,
                &mut object_keys,
                &mut pending_key,
                true,
            ),
            OP_TABLE_CELL => decode_table_cell_cmd(&mut cursor, &mut tables, false),
            OP_TABLE_CELL_V2 => decode_table_cell_cmd(&mut cursor, &mut tables, true),
            OP_BAR_COLOR => match (cursor.u32(), cursor.u32()) {
                (Some(idx), Some(color)) => {
                    bar_colors.push((idx as usize, unpack_study_color(color)));
                    true
                }
                _ => false,
            },
            OP_BG_COLOR => match (cursor.u32(), cursor.u32()) {
                (Some(idx), Some(color)) => {
                    bg_colors.push((idx as usize, unpack_study_color(color)));
                    true
                }
                _ => false,
            },
            OP_PLOT_COLOR => match (cursor.u8(), cursor.u32(), cursor.u32()) {
                (Some(out_idx), Some(bar_idx), Some(color)) => {
                    plot_colors.push((
                        usize::from(out_idx),
                        bar_idx as usize,
                        unpack_study_color(color),
                    ));
                    true
                }
                _ => false,
            },
            OP_FILL_COLOR => match (cursor.u8(), cursor.u32(), cursor.u32()) {
                (Some(fill_idx), Some(bar_idx), Some(color)) => {
                    fill_bar_colors.push((
                        usize::from(fill_idx),
                        bar_idx as usize,
                        unpack_study_color(color),
                    ));
                    true
                }
                _ => false,
            },
            OP_PLOT_CANDLE => match (
                cursor.u32(),
                cursor.u8(),
                cursor.f64(),
                cursor.f64(),
                cursor.f64(),
                cursor.f64(),
                cursor.u32(),
                cursor.u32(),
                cursor.u32(),
            ) {
                (
                    Some(bar_idx),
                    Some(as_bars),
                    Some(o),
                    Some(h),
                    Some(l),
                    Some(c),
                    Some(body_c),
                    Some(wick_c),
                    Some(border_c),
                ) => {
                    if o.is_finite()
                        && h.is_finite()
                        && l.is_finite()
                        && c.is_finite()
                        && let Some(&ts) = timestamps.get(bar_idx as usize)
                    {
                        candles.push((
                            bar_idx as usize,
                            as_bars != 0,
                            StudyCandleBar {
                                timestamp_unix_nanos: ts,
                                open: o,
                                high: h,
                                low: l,
                                close: c,
                                body_color: ((body_c & 0xFF) != 0)
                                    .then(|| unpack_study_color(body_c)),
                                wick_color: ((wick_c & 0xFF) != 0)
                                    .then(|| unpack_study_color(wick_c)),
                                border_color: ((border_c & 0xFF) != 0)
                                    .then(|| unpack_study_color(border_c)),
                            },
                        ));
                    }
                    true
                }
                _ => false,
            },
            OP_ALERT => decode_alert_cmd(&mut cursor, timestamps, &mut alerts),
            OP_LOG => decode_log_cmd(&mut cursor, &mut logs),
            OP_STRATEGY_ENTRY => match (
                cursor.u32(),
                cursor.u8(),
                cursor.f64(),
                cursor.f64(),
                cursor.text(),
            ) {
                (Some(bar_idx), Some(dir), Some(qty), Some(limit), Some(id)) => {
                    if strategy_commands.len() < crate::strategy::MAX_STRATEGY_TRADES * 2 {
                        let direction = if dir == 0 {
                            crate::strategy::StrategyDirection::Long
                        } else {
                            crate::strategy::StrategyDirection::Short
                        };
                        strategy_commands.push(crate::strategy::StrategyCommand::Entry {
                            bar_index: bar_idx as usize,
                            id,
                            direction,
                            qty,
                            limit_price: limit.is_finite().then_some(limit),
                        });
                    } else {
                        commands_truncated = true;
                    }
                    true
                }
                _ => false,
            },
            OP_STRATEGY_EXIT => match (
                cursor.u32(),
                cursor.f64(),
                cursor.f64(),
                cursor.text(),
                cursor.text(),
            ) {
                (Some(bar_idx), Some(tp), Some(sl), Some(id), Some(from_entry)) => {
                    if strategy_commands.len() < crate::strategy::MAX_STRATEGY_TRADES * 2 {
                        strategy_commands.push(crate::strategy::StrategyCommand::Exit {
                            bar_index: bar_idx as usize,
                            id,
                            from_entry,
                            profit_price: tp.is_finite().then_some(tp),
                            loss_price: sl.is_finite().then_some(sl),
                        });
                    } else {
                        commands_truncated = true;
                    }
                    true
                }
                _ => false,
            },
            OP_STRATEGY_CLOSE => match (cursor.u32(), cursor.text()) {
                (Some(bar_idx), Some(id)) => {
                    if strategy_commands.len() < crate::strategy::MAX_STRATEGY_TRADES * 2 {
                        strategy_commands.push(crate::strategy::StrategyCommand::Close {
                            bar_index: bar_idx as usize,
                            id,
                        });
                    } else {
                        commands_truncated = true;
                    }
                    true
                }
                _ => false,
            },
            OP_STRATEGY_CLOSE_ALL => match cursor.u32() {
                Some(bar_idx) => {
                    if strategy_commands.len() < crate::strategy::MAX_STRATEGY_TRADES * 2 {
                        strategy_commands.push(crate::strategy::StrategyCommand::CloseAll {
                            bar_index: bar_idx as usize,
                        });
                    } else {
                        commands_truncated = true;
                    }
                    true
                }
                None => false,
            },
            OP_STRATEGY_ENTRY_EX => match (
                cursor.u32(),
                cursor.u8(),
                cursor.f64(),
                cursor.f64(),
                cursor.f64(),
                cursor.text(),
                cursor.text(),
            ) {
                (
                    Some(bar_idx),
                    Some(dir),
                    Some(qty),
                    Some(limit),
                    Some(stop),
                    Some(id),
                    Some(oca),
                ) => {
                    if strategy_commands.len() < crate::strategy::MAX_STRATEGY_TRADES * 2 {
                        let direction = if dir == 0 {
                            crate::strategy::StrategyDirection::Long
                        } else {
                            crate::strategy::StrategyDirection::Short
                        };
                        strategy_commands.push(crate::strategy::StrategyCommand::EntryOrder {
                            bar_index: bar_idx as usize,
                            id,
                            direction,
                            qty,
                            limit_price: limit.is_finite().then_some(limit),
                            stop_price: stop.is_finite().then_some(stop),
                            oca_group: (!oca.is_empty()).then_some(oca),
                        });
                    } else {
                        commands_truncated = true;
                    }
                    true
                }
                _ => false,
            },
            OP_STRATEGY_EXIT_TRAILING => match (
                cursor.u32(),
                cursor.f64(),
                cursor.f64(),
                cursor.f64(),
                cursor.f64(),
                cursor.text(),
                cursor.text(),
            ) {
                (
                    Some(bar_idx),
                    Some(tp),
                    Some(sl),
                    Some(trail_price),
                    Some(trail_offset),
                    Some(id),
                    Some(from_entry),
                ) => {
                    if strategy_commands.len() < crate::strategy::MAX_STRATEGY_TRADES * 2 {
                        strategy_commands.push(crate::strategy::StrategyCommand::ExitTrailing {
                            bar_index: bar_idx as usize,
                            id,
                            from_entry,
                            profit_price: tp.is_finite().then_some(tp),
                            loss_price: sl.is_finite().then_some(sl),
                            trail_price: trail_price.is_finite().then_some(trail_price),
                            trail_offset: trail_offset.is_finite().then_some(trail_offset),
                        });
                    } else {
                        commands_truncated = true;
                    }
                    true
                }
                _ => false,
            },
            OP_STRATEGY_CANCEL => match (cursor.u32(), cursor.text()) {
                (Some(bar_idx), Some(id)) => {
                    if strategy_commands.len() < crate::strategy::MAX_STRATEGY_TRADES * 2 {
                        strategy_commands.push(crate::strategy::StrategyCommand::Cancel {
                            bar_index: bar_idx as usize,
                            id,
                        });
                    } else {
                        commands_truncated = true;
                    }
                    true
                }
                _ => false,
            },
            OP_STRATEGY_CANCEL_ALL => match cursor.u32() {
                Some(bar_idx) => {
                    if strategy_commands.len() < crate::strategy::MAX_STRATEGY_TRADES * 2 {
                        strategy_commands.push(crate::strategy::StrategyCommand::CancelAll {
                            bar_index: bar_idx as usize,
                        });
                    } else {
                        commands_truncated = true;
                    }
                    true
                }
                None => false,
            },
            _ => false,
        };
        if !matches!(
            op,
            OP_KEYED_PREFIX | OP_ANCHOR_PREFIX | OP_BOX_TEXT_CTRL_PREFIX | OP_POLYLINE_FILL_PREFIX
        ) {
            pending_anchor = StudyHorizontalAnchor::Time;
        }
        if !ok {
            break;
        }
    }

    // Auto-emit crisp chart entry/exit markers for strategy trades when room remains in scene.
    let strategy_report = if strategy_commands.is_empty() {
        None
    } else {
        let mut report =
            crate::strategy::evaluate_strategy(bars, &strategy_commands, strategy_config);
        report.commands_truncated = commands_truncated;
        for trade in report.trades.iter().rev().take(128).rev() {
            if objects.len() + 2 > MAXIMUM_STUDY_SCENE_OBJECTS {
                break;
            }
            let (entry_style, entry_color, entry_label) = match trade.direction {
                crate::strategy::StrategyDirection::Long => (
                    StudyLabelStyle::ArrowUp,
                    StudyColor::rgb(34, 197, 94),
                    format!("L {}", trade.entry_id),
                ),
                crate::strategy::StrategyDirection::Short => (
                    StudyLabelStyle::ArrowDown,
                    StudyColor::rgb(239, 68, 68),
                    format!("S {}", trade.entry_id),
                ),
            };
            objects.push(StudySceneObject::Label(StudyLabelObject {
                point: StudyPoint::new(trade.entry_timestamp_ns, trade.entry_price),
                text: entry_label,
                style: entry_style,
                size: StudyTextSize::Small,
                color: entry_color,
                text_color: StudyColor::rgb(255, 255, 255),
                x_anchor: StudyHorizontalAnchor::Time,
            }));
            object_keys.push(None);
            let exit_color = if trade.net_pnl >= 0.0 {
                StudyColor::rgb(34, 197, 94)
            } else {
                StudyColor::rgb(239, 68, 68)
            };
            objects.push(StudySceneObject::Label(StudyLabelObject {
                point: StudyPoint::new(trade.exit_timestamp_ns, trade.exit_price),
                text: format!("{:+.2}", trade.net_pnl),
                style: StudyLabelStyle::LabelDown,
                size: StudyTextSize::Small,
                color: exit_color,
                text_color: StudyColor::rgb(255, 255, 255),
                x_anchor: StudyHorizontalAnchor::Time,
            }));
            object_keys.push(None);
        }
        Some(report)
    };

    for table in tables.into_values() {
        if objects.len() < MAXIMUM_STUDY_SCENE_OBJECTS {
            objects.push(StudySceneObject::Table(table));
            object_keys.push(None);
        }
    }
    DecodedWasmScene {
        objects,
        object_keys,
        deleted_keys,
        line_fills,
        bar_colors,
        bg_colors,
        plot_colors,
        fill_bar_colors,
        candles,
        alerts,
        logs,
        strategy_report,
    }
}

fn reconcile_wasm_scene(
    scene: &mut StudySceneState,
    objects: Vec<StudySceneObject>,
    object_keys: &[Option<u64>],
    deleted_keys: &[u64],
    line_fills: &[(usize, usize, StudyColor)],
    keyed_map: &mut BTreeMap<u64, StudySceneObjectId>,
) -> Result<(), String> {
    for key in deleted_keys {
        if let Some(id) = keyed_map.remove(key) {
            scene.delete(id);
        }
    }
    let reserved_ids: std::collections::BTreeSet<StudySceneObjectId> =
        keyed_map.values().copied().collect();
    let existing_unkeyed: Vec<_> = scene
        .iter()
        .map(|(id, _)| id)
        .filter(|id| !reserved_ids.contains(id))
        .collect();

    let mut assigned_ids = Vec::with_capacity(objects.len() + line_fills.len());
    let mut unkeyed_cursor = 0usize;
    for (idx, next_obj) in objects.into_iter().enumerate() {
        let key_opt = object_keys.get(idx).copied().flatten();
        if let Some(key) = key_opt {
            if let Some(&existing_id) = keyed_map.get(&key)
                && scene.get(existing_id).is_some()
            {
                if scene.get(existing_id) != Some(&next_obj) {
                    scene.update(existing_id, next_obj)?;
                }
                assigned_ids.push(existing_id);
            } else {
                let id = scene.insert(next_obj)?;
                keyed_map.insert(key, id);
                assigned_ids.push(id);
            }
        } else if let Some(&existing_id) = existing_unkeyed.get(unkeyed_cursor) {
            if scene.get(existing_id) != Some(&next_obj) {
                scene.update(existing_id, next_obj)?;
            }
            assigned_ids.push(existing_id);
            unkeyed_cursor += 1;
        } else {
            let id = scene.insert(next_obj)?;
            assigned_ids.push(id);
        }
    }
    for &(idx_a, idx_b, color) in line_fills {
        if let (Some(&first_line), Some(&second_line)) =
            (assigned_ids.get(idx_a), assigned_ids.get(idx_b))
        {
            let fill_obj = StudySceneObject::LineFill(StudyLineFillObject {
                first_line,
                second_line,
                color,
            });
            if let Some(&existing_id) = existing_unkeyed.get(unkeyed_cursor) {
                if scene.get(existing_id) != Some(&fill_obj) {
                    scene.update(existing_id, fill_obj)?;
                }
                unkeyed_cursor += 1;
            } else if scene.len() < MAXIMUM_STUDY_SCENE_OBJECTS {
                scene.insert(fill_obj)?;
            }
        }
    }
    for &stale_id in &existing_unkeyed[unkeyed_cursor..] {
        scene.delete(stale_id);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn apply_decoded_wasm_scene(
    context: &mut StudyExecutionContext<'_>,
    decoded: DecodedWasmScene,
    slice_start: usize,
    write_from: usize,
    write_to: usize,
    keyed_ids: &mut BTreeMap<u64, StudySceneObjectId>,
) -> Result<(), String> {
    reconcile_wasm_scene(
        context.scene_mut(),
        decoded.objects,
        &decoded.object_keys,
        &decoded.deleted_keys,
        &decoded.line_fills,
        keyed_ids,
    )?;
    for (local_idx, color) in decoded.bar_colors {
        let row = slice_start.saturating_add(local_idx);
        if row >= write_from && row < write_to {
            context.set_bar_color(row, (color.a != 0).then_some(color))?;
        }
    }
    for (local_idx, color) in decoded.bg_colors {
        let row = slice_start.saturating_add(local_idx);
        if row >= write_from && row < write_to {
            context.set_background_color(row, (color.a != 0).then_some(color))?;
        }
    }
    for (out_idx, local_idx, color) in decoded.plot_colors {
        let row = slice_start.saturating_add(local_idx);
        if row >= write_from
            && row < write_to
            && let Some(output) = context.output(out_idx)
        {
            output.set_point_color(row, (color.a != 0).then_some(color))?;
        }
    }
    for (fill_idx, local_idx, color) in decoded.fill_bar_colors {
        let row = slice_start.saturating_add(local_idx);
        if row >= write_from && row < write_to {
            context
                .set_fill_bar_color(fill_idx, row, (color.a != 0).then_some(color))
                .map_err(str::to_string)?;
        }
    }
    for (local_idx, as_bars, candle) in decoded.candles {
        let row = slice_start.saturating_add(local_idx);
        if row >= write_from && row < write_to {
            context
                .set_candle(row, candle, as_bars)
                .map_err(str::to_string)?;
        }
    }
    for alert in decoded.alerts {
        context.emit_alert(alert)?;
    }
    Ok(())
}

fn checked_wasm_sizes(
    input_bytes: usize,
    out_bytes: usize,
    bar_count: usize,
    output_count: usize,
    limits: StudySandboxLimits,
) -> Result<(u32, u32, u32, u32), WasmSandboxError> {
    let input_len_u32 =
        u32::try_from(input_bytes).map_err(|_| WasmSandboxError::AllocationFailed {
            requested_bytes: input_bytes,
        })?;
    let out_len_u32 = u32::try_from(out_bytes).map_err(|_| WasmSandboxError::AllocationFailed {
        requested_bytes: out_bytes,
    })?;
    let bar_count_u32 = u32::try_from(bar_count).map_err(|_| WasmSandboxError::InputTooLarge {
        maximum: limits.max_output_points,
        actual: bar_count,
    })?;
    let out_count_u32 = u32::try_from(output_count).unwrap_or(1);
    Ok((input_len_u32, out_len_u32, bar_count_u32, out_count_u32))
}

fn alloc_guest(
    store: &mut Store<SandboxStoreState>,
    alloc_fn: wasmi::TypedFunc<u32, u32>,
    byte_len_u32: u32,
    requested_bytes: usize,
) -> Result<u32, WasmSandboxError> {
    let ptr = alloc_fn
        .call(store, byte_len_u32)
        .map_err(|err| classify_wasmi_error(&err, false))?;
    if ptr == 0 {
        return Err(WasmSandboxError::AllocationFailed { requested_bytes });
    }
    Ok(ptr)
}

fn decode_output_f64_values(
    raw_output: &[u8],
    bar_count: usize,
) -> Result<Vec<Option<f64>>, WasmSandboxError> {
    let mut values = Vec::with_capacity(bar_count);
    for (index, &bytes) in raw_output.as_chunks::<8>().0.iter().enumerate() {
        let value = f64::from_le_bytes(bytes);
        if value.is_nan() {
            values.push(None);
        } else if value.is_finite() {
            values.push(Some(value));
        } else {
            return Err(WasmSandboxError::InvalidOutputValue { index });
        }
    }
    Ok(values)
}

fn pack_columnar_ohlcv_f64(bars: &StudySandboxColumnarBars) -> Vec<u8> {
    let n = bars.len();
    let mut out = Vec::with_capacity(n * INPUT_COLUMN_COUNT * size_of::<f64>());
    let push_col = |out: &mut Vec<u8>, col: &[i64], scale: u8| {
        for &raw in col {
            let val = fixed_point_to_f64(raw, scale).unwrap_or(f64::NAN);
            out.extend_from_slice(&val.to_le_bytes());
        }
    };
    push_col(&mut out, &bars.open, bars.price_scale);
    push_col(&mut out, &bars.high, bars.price_scale);
    push_col(&mut out, &bars.low, bars.price_scale);
    push_col(&mut out, &bars.close, bars.price_scale);
    push_col(&mut out, &bars.volume, bars.quantity_scale);
    out
}

fn classify_wasmi_error(err: &wasmi::Error, is_instantiation: bool) -> WasmSandboxError {
    if let Some(trap_code) = err.as_trap_code() {
        return match trap_code {
            TrapCode::OutOfFuel => WasmSandboxError::FuelExhausted,
            other => WasmSandboxError::GuestTrap(format!("{other:?}")),
        };
    }
    let message = err.to_string();
    let lower = message.to_ascii_lowercase();
    if lower.contains("out of fuel") {
        return WasmSandboxError::FuelExhausted;
    }
    if lower.contains("memory") && (lower.contains("limit") || lower.contains("grow")) {
        return WasmSandboxError::MemoryLimitExceeded;
    }
    if is_instantiation {
        WasmSandboxError::InstantiationFailed(message)
    } else {
        WasmSandboxError::GuestTrap(message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::toolchain::{PreviewFixturePreset, StudyPreviewFixture};

    /// Valid ABI v1 module that computes `(high + low) / 2.0` (HL2 midpoint) for every bar.
    const VALID_HL2_WAT: &str = r#"
        (module
            (memory (export "memory") 2)
            (global $heap (mut i32) (i32.const 1024))
            (func (export "aeris_study_abi_version") (result i32)
                (i32.const 1)
            )
            (func (export "aeris_study_alloc") (param $len i32) (result i32)
                (local $ptr i32)
                (local.set $ptr (global.get $heap))
                (global.set $heap (i32.add (local.get $ptr) (local.get $len)))
                (local.get $ptr)
            )
            (func (export "aeris_study_calculate")
                (param $bars i32) (param $n i32) (param $out i32) (result i32)
                (local $i i32)
                (local $high_base i32)
                (local $low_base i32)
                (local $off i32)
                (local $h f64)
                (local $l f64)
                ;; high is column 1, low is column 2 (each column = n * 8 bytes)
                (local.set $high_base (i32.add (local.get $bars) (i32.mul (local.get $n) (i32.const 8))))
                (local.set $low_base  (i32.add (local.get $bars) (i32.mul (local.get $n) (i32.const 16))))
                (local.set $i (i32.const 0))
                (block $done
                    (loop $loop
                        (br_if $done (i32.ge_u (local.get $i) (local.get $n)))
                        (local.set $off (i32.mul (local.get $i) (i32.const 8)))
                        (local.set $h (f64.load (i32.add (local.get $high_base) (local.get $off))))
                        (local.set $l (f64.load (i32.add (local.get $low_base)  (local.get $off))))
                        (f64.store
                            (i32.add (local.get $out) (local.get $off))
                            (f64.div (f64.add (local.get $h) (local.get $l)) (f64.const 2.0))
                        )
                        (local.set $i (i32.add (local.get $i) (i32.const 1)))
                        (br $loop)
                    )
                )
                (i32.const 0)
            )
        )
    "#;

    /// Adversarial module with an infinite loop inside `aeris_study_calculate`.
    const INFINITE_LOOP_WAT: &str = r#"
        (module
            (memory (export "memory") 2)
            (global $heap (mut i32) (i32.const 1024))
            (func (export "aeris_study_abi_version") (result i32) (i32.const 1))
            (func (export "aeris_study_alloc") (param $len i32) (result i32)
                (local $ptr i32)
                (local.set $ptr (global.get $heap))
                (global.set $heap (i32.add (local.get $ptr) (local.get $len)))
                (local.get $ptr)
            )
            (func (export "aeris_study_calculate")
                (param $bars i32) (param $n i32) (param $out i32) (result i32)
                (loop $forever
                    (br $forever)
                )
                (i32.const 0)
            )
        )
    "#;

    /// Adversarial module declaring a host import (`wasi_snapshot_preview1.fd_write`).
    const DISALLOWED_IMPORT_WAT: &str = r#"
        (module
            (import "wasi_snapshot_preview1" "fd_write" (func $fd_write (param i32)))
            (memory (export "memory") 1)
            (func (export "aeris_study_abi_version") (result i32) (i32.const 1))
            (func (export "aeris_study_alloc") (param i32) (result i32) (i32.const 1024))
            (func (export "aeris_study_calculate") (param i32 i32 i32) (result i32) (i32.const 0))
        )
    "#;

    /// Module reporting an unsupported ABI version (99).
    const WRONG_ABI_WAT: &str = r#"
        (module
            (memory (export "memory") 1)
            (func (export "aeris_study_abi_version") (result i32) (i32.const 99))
            (func (export "aeris_study_alloc") (param i32) (result i32) (i32.const 1024))
            (func (export "aeris_study_calculate") (param i32 i32 i32) (result i32) (i32.const 0))
        )
    "#;

    /// Adversarial module attempting to grow memory past the host limit.
    const MEMORY_BOMB_WAT: &str = r#"
        (module
            (memory (export "memory") 1)
            (func (export "aeris_study_abi_version") (result i32) (i32.const 1))
            (func (export "aeris_study_alloc") (param $len i32) (result i32)
                ;; Try to grow by 512 pages (32 MiB) > 16 MiB limit; return 0 on failure.
                (if (i32.eq (memory.grow (i32.const 512)) (i32.const -1))
                    (then (return (i32.const 0)))
                )
                (i32.const 1024)
            )
            (func (export "aeris_study_calculate") (param i32 i32 i32) (result i32) (i32.const 0))
        )
    "#;

    #[test]
    fn valid_wasm_study_computes_exact_hl2_and_meters_fuel() {
        let limits = StudySandboxLimits::default();
        let compiled = CompiledWasmStudy::from_bytes(VALID_HL2_WAT.as_bytes(), limits)
            .expect("valid WAT compiles and passes ABI v1 check");
        let fixture = StudyPreviewFixture::generate(PreviewFixturePreset::Uptrend, 30, 60);

        let result = compiled
            .execute_columnar(&fixture.bars, limits)
            .expect("valid wasm study executes cleanly");
        assert_eq!(result.values.len(), 30);
        assert!(result.fuel_consumed > 0);
        assert!(result.fuel_consumed < limits.max_instruction_fuel);

        for (i, val) in result.values.iter().enumerate() {
            let expected_h = fixed_point_to_f64(fixture.bars.high[i], fixture.bars.price_scale)
                .expect("finite high");
            let expected_l = fixed_point_to_f64(fixture.bars.low[i], fixture.bars.price_scale)
                .expect("finite low");
            let expected = f64::midpoint(expected_h, expected_l);
            let actual = val.expect("non-gap value");
            assert!(
                (actual - expected).abs() < 1e-9,
                "bar {i}: expected {expected}, got {actual}"
            );
        }
    }

    #[test]
    fn infinite_loop_wasm_traps_deterministically_on_fuel_exhaustion() {
        let limits = StudySandboxLimits {
            max_instruction_fuel: 50_000,
            ..StudySandboxLimits::default()
        };
        let compiled = CompiledWasmStudy::from_bytes(INFINITE_LOOP_WAT.as_bytes(), limits)
            .expect("module compiles");
        let fixture = StudyPreviewFixture::generate(PreviewFixturePreset::Uptrend, 10, 60);

        let err = compiled
            .execute_columnar(&fixture.bars, limits)
            .expect_err("infinite loop must trap on fuel");
        assert_eq!(err, WasmSandboxError::FuelExhausted);
    }

    #[test]
    fn disallowed_host_imports_are_rejected_at_compile_time() {
        let limits = StudySandboxLimits::default();
        let err = CompiledWasmStudy::from_bytes(DISALLOWED_IMPORT_WAT.as_bytes(), limits)
            .expect_err("module with host imports must be denied");
        assert_eq!(
            err,
            WasmSandboxError::ImportDenied {
                module: "wasi_snapshot_preview1".to_string(),
                name: "fd_write".to_string(),
            }
        );
    }

    #[test]
    fn wrong_abi_version_is_rejected_at_validation() {
        let limits = StudySandboxLimits::default();
        let err = CompiledWasmStudy::from_bytes(WRONG_ABI_WAT.as_bytes(), limits)
            .expect_err("mismatched ABI version must be rejected");
        assert_eq!(
            err,
            WasmSandboxError::AbiVersionMismatch {
                expected: STUDY_SANDBOX_ABI_VERSION,
                actual: 99,
            }
        );
    }

    #[test]
    fn excessive_memory_growth_is_blocked_by_store_limits() {
        let limits = StudySandboxLimits::default();
        let compiled = CompiledWasmStudy::from_bytes(MEMORY_BOMB_WAT.as_bytes(), limits)
            .expect("module compiles");
        let fixture = StudyPreviewFixture::generate(PreviewFixturePreset::Uptrend, 5, 60);

        let err = compiled
            .execute_columnar(&fixture.bars, limits)
            .expect_err("32 MiB growth must fail against 16 MiB store limit");
        assert!(matches!(err, WasmSandboxError::AllocationFailed { .. }));
    }

    #[test]
    fn scene_decoder_parses_bounded_alerts_and_logs() {
        let bars = StudySandboxColumnarBars {
            price_scale: 2,
            quantity_scale: 0,
            timestamps_unix_nanos: vec![1_000_000_000_i64, 2_000_000_000, 3_000_000_000],
            open: vec![10000, 10100, 10200],
            high: vec![10500, 10600, 10700],
            low: vec![9900, 10000, 10100],
            close: vec![10100, 10200, 10300],
            volume: vec![10, 20, 30],
        };
        let mut buf = Vec::new();

        // Emit 20 alerts (> MAXIMUM_STUDY_ALERTS_PER_WAVE = 16) to verify hard cap.
        for i in 0..20_u32 {
            let cond = format!("cond_{i}");
            let msg = format!("Alert #{i}");
            buf.push(OP_ALERT);
            buf.extend_from_slice(&(i % 3).to_le_bytes());
            buf.push((i % 3) as u8);
            buf.extend_from_slice(&u16::try_from(cond.len()).unwrap().to_le_bytes());
            buf.extend_from_slice(cond.as_bytes());
            buf.extend_from_slice(&u16::try_from(msg.len()).unwrap().to_le_bytes());
            buf.extend_from_slice(msg.as_bytes());
        }

        // Emit 3 logs across all severity levels.
        for (level, text) in [(0_u8, "hello"), (1_u8, "careful"), (2_u8, "boom")] {
            buf.push(OP_LOG);
            buf.push(level);
            buf.extend_from_slice(&u16::try_from(text.len()).unwrap().to_le_bytes());
            buf.extend_from_slice(text.as_bytes());
        }

        let decoded = decode_wasm_scene_commands_with_config(
            &buf,
            &bars,
            crate::strategy::StrategyConfig::default(),
        );
        assert_eq!(decoded.alerts.len(), MAXIMUM_STUDY_ALERTS_PER_WAVE);
        assert_eq!(decoded.alerts[0].condition_id, "cond_0");
        assert_eq!(decoded.alerts[0].bar_timestamp_unix_nanos, 1_000_000_000);
        assert_eq!(decoded.alerts[0].frequency, StudyAlertFrequency::OncePerBar);
        assert_eq!(
            decoded.alerts[1].frequency,
            StudyAlertFrequency::OncePerBarClose
        );
        assert_eq!(decoded.alerts[2].frequency, StudyAlertFrequency::EveryTick);

        assert_eq!(decoded.logs.len(), 3);
        assert_eq!(decoded.logs[0].level, WasmStudyLogLevel::Info);
        assert_eq!(decoded.logs[0].message, "hello");
        assert_eq!(decoded.logs[1].level, WasmStudyLogLevel::Warn);
        assert_eq!(decoded.logs[2].level, WasmStudyLogLevel::Error);
    }

    #[test]
    fn phase_2_scene_decoder_handles_box_text_line_fill_plot_color_and_shapes() {
        let bars = StudySandboxColumnarBars {
            price_scale: 2,
            quantity_scale: 0,
            timestamps_unix_nanos: vec![1_000_000_000_i64, 2_000_000_000, 3_000_000_000],
            open: vec![10000, 10100, 10200],
            high: vec![10500, 10600, 10700],
            low: vec![9900, 10000, 10100],
            close: vec![10100, 10200, 10300],
            volume: vec![10, 20, 30],
        };
        let mut buf = Vec::new();
        // OP_BOX_EX with text & dashed border
        buf.push(OP_BOX_EX);
        buf.extend_from_slice(&0.0_f64.to_le_bytes());
        buf.extend_from_slice(&105.0_f64.to_le_bytes());
        buf.extend_from_slice(&2.0_f64.to_le_bytes());
        buf.extend_from_slice(&100.0_f64.to_le_bytes());
        buf.extend_from_slice(&0x22c5_5eff_u32.to_le_bytes());
        buf.extend_from_slice(&0x22c5_5e40_u32.to_le_bytes());
        buf.push(1);
        buf.push(1); // dashed
        buf.extend_from_slice(&0xffff_ffff_u32.to_le_bytes());
        buf.extend_from_slice(&3_u16.to_le_bytes());
        buf.extend_from_slice(b"FVG");

        // Two OP_LINEs + OP_LINE_FILL between them
        for y in [105.0_f64, 100.0_f64] {
            buf.push(OP_LINE);
            buf.extend_from_slice(&0.0_f64.to_le_bytes());
            buf.extend_from_slice(&y.to_le_bytes());
            buf.extend_from_slice(&2.0_f64.to_le_bytes());
            buf.extend_from_slice(&y.to_le_bytes());
            buf.extend_from_slice(&0x38bd_f8ff_u32.to_le_bytes());
            buf.push(1);
            buf.push(0);
            buf.push(0);
        }
        buf.push(OP_LINE_FILL);
        buf.extend_from_slice(&0_u32.to_le_bytes());
        buf.extend_from_slice(&1_u32.to_le_bytes());
        buf.extend_from_slice(&0x38bd_f830_u32.to_le_bytes());

        // OP_PLOT_COLOR on output 0 bar 2
        buf.push(OP_PLOT_COLOR);
        buf.push(0);
        buf.extend_from_slice(&2_u32.to_le_bytes());
        buf.extend_from_slice(&0xef44_44ff_u32.to_le_bytes());

        // OP_PLOT_SHAPE AboveBar with TriangleDown (7)
        buf.push(OP_PLOT_SHAPE);
        buf.extend_from_slice(&1_u32.to_le_bytes());
        buf.push(0); // AboveBar -> bar.high (106.0)
        buf.extend_from_slice(&0.0_f64.to_le_bytes());
        buf.push(7); // TriangleDown
        buf.extend_from_slice(&0xef44_44ff_u32.to_le_bytes());
        buf.extend_from_slice(&0xffff_ffff_u32.to_le_bytes());
        buf.extend_from_slice(&4_u16.to_le_bytes());
        buf.extend_from_slice(b"SELL");

        let decoded = decode_wasm_scene_commands_with_config(
            &buf,
            &bars,
            crate::strategy::StrategyConfig::default(),
        );
        assert_eq!(decoded.objects.len(), 4); // box + 2 lines + shape
        assert_eq!(decoded.line_fills.len(), 1);
        assert_eq!(decoded.plot_colors.len(), 1);
        assert_eq!(decoded.plot_colors[0].0, 0);
        assert_eq!(decoded.plot_colors[0].1, 2);

        if let StudySceneObject::Box(bx) = &decoded.objects[0] {
            assert_eq!(bx.text.as_deref(), Some("FVG"));
            assert_eq!(bx.border_style, StudyLineStyle::Dashed);
        } else {
            panic!("expected Box at index 0");
        }
        if let StudySceneObject::Label(lbl) = &decoded.objects[3] {
            assert_eq!(lbl.style, StudyLabelStyle::TriangleDown);
            assert!((lbl.point.price - 106.0).abs() < 1e-9);
            assert_eq!(lbl.text, "SELL");
        } else {
            panic!("expected Label shape at index 3");
        }
    }

    #[test]
    fn incremental_wasm_host_transaction_rolls_back_memory_on_failure_and_restores() {
        // Minimal WAT module exporting `aeris_study_on_bar` that increments an i32 counter in
        // linear memory at offset 0 on each step and traps when close < 0.0.
        let wat = r#"
            (module
              (memory (export "memory") 1)
              (global $heap (mut i32) (i32.const 1024))
              (func (export "aeris_study_abi_version") (result i32) (i32.const 1))
              (func (export "aeris_study_alloc") (param $n i32) (result i32)
                (local $p i32)
                (local.set $p (global.get $heap))
                (global.set $heap (i32.add (local.get $p) (local.get $n)))
                (local.get $p))
              (func (export "aeris_study_calculate") (param i32 i32 i32) (result i32) (i32.const 0))
              (func (export "aeris_study_on_bar")
                (param $idx i32) (param $flags i32)
                (param $o f64) (param $h f64) (param $l f64) (param $c f64) (param $v f64)
                (param $ts i64) (param $out i32) (param $cnt i32)
                (result i32)
                (local $n i32)
                (if (f64.lt (local.get $c) (f64.const 0.0))
                  (then (return (i32.const -1))))
                (local.set $n (i32.add (i32.load (i32.const 0)) (i32.const 1)))
                (i32.store (i32.const 0) (local.get $n))
                (f64.store (local.get $out) (f64.convert_i32_s (local.get $n)))
                (i32.const 0))
            )
        "#;
        let limits = StudySandboxLimits::default();
        let compiled = CompiledWasmStudy::from_bytes(wat.as_bytes(), limits).expect("compiles");
        assert!(compiled.supports_incremental());

        let meta = WasmStudyMeta::default();
        let mut inst = compiled
            .instantiate_incremental(&[], &[], &meta, limits)
            .expect("instantiates");

        // Step 1 succeeds: counter becomes 1.
        let (v1, _) = inst
            .step_bar(0, true, true, 10.0, 11.0, 9.0, 10.5, 1.0, 100, 1)
            .expect("step 1");
        assert_eq!(v1, vec![Some(1.0)]);
        let (total, prefix) = inst.snapshot_memory_trimmed();

        // Step 2 mutates linear memory to 2.
        let (v2, _) = inst
            .step_bar(1, true, true, 10.0, 11.0, 9.0, 10.5, 1.0, 200, 1)
            .expect("step 2");
        assert_eq!(v2, vec![Some(2.0)]);

        // Host transaction rollback restores linear memory back to snapshot (counter = 1).
        inst.restore_memory_trimmed(total, &prefix)
            .expect("restores snapshot");
        let (v3, _) = inst
            .step_bar(1, true, true, 10.0, 11.0, 9.0, 10.5, 1.0, 200, 1)
            .expect("step after rollback");
        assert_eq!(v3, vec![Some(2.0)]);
    }

    #[test]
    fn wasm_scene_anchor_prefix_decodes_left_and_right_edge_px_without_leaking() {
        let bars = StudySandboxColumnarBars {
            price_scale: 2,
            quantity_scale: 0,
            timestamps_unix_nanos: vec![1_000_000_000, 2_000_000_000],
            open: vec![10_000, 10_100],
            high: vec![10_200, 10_300],
            low: vec![9_900, 10_000],
            close: vec![10_100, 10_200],
            volume: vec![10, 20],
        };
        let mut buf = Vec::new();
        // 1. Right-edge clamped BoxZone with box text control prefix (0px .. 64.5px from right price axis)
        buf.push(OP_ANCHOR_PREFIX);
        buf.push(2); // RightEdgePx
        buf.push(OP_BOX_TEXT_CTRL_PREFIX);
        buf.push(1); // StudyTextOverflow::Hide
        buf.extend_from_slice(&4_000_i32.to_le_bytes());
        buf.push(0); // auto_contrast = false
        buf.push(OP_BOX_V2);
        buf.extend_from_slice(&0.0_f64.to_le_bytes());
        buf.extend_from_slice(&102.0_f64.to_le_bytes());
        buf.extend_from_slice(&64.5_f64.to_le_bytes());
        buf.extend_from_slice(&100.0_f64.to_le_bytes());
        buf.extend_from_slice(&0x00E5_FFFF_u32.to_le_bytes());
        buf.extend_from_slice(&0x00E5_FF88_u32.to_le_bytes());
        buf.push(1);
        buf.push(0);
        buf.push(0);
        buf.extend_from_slice(&0xFFFF_FFFF_u32.to_le_bytes());
        buf.push(1);
        buf.push(1);
        buf.push(2);
        buf.extend_from_slice(&0_u16.to_le_bytes());

        // 2. Left-edge clamped Polyline (0px .. 90px from left edge)
        buf.push(OP_ANCHOR_PREFIX);
        buf.push(1); // LeftEdgePx
        buf.push(OP_POLYLINE);
        buf.extend_from_slice(&2_u16.to_le_bytes());
        buf.extend_from_slice(&0xFFFF_FFFF_u32.to_le_bytes());
        buf.push(2);
        buf.push(0);
        buf.extend_from_slice(&0.0_f64.to_le_bytes());
        buf.extend_from_slice(&100.0_f64.to_le_bytes());
        buf.extend_from_slice(&90.0_f64.to_le_bytes());
        buf.extend_from_slice(&101.0_f64.to_le_bytes());

        // 3. Subsequent unprefixed Line must revert to Time anchor (no prefix leak).
        buf.push(OP_LINE);
        buf.extend_from_slice(&0.0_f64.to_le_bytes());
        buf.extend_from_slice(&100.0_f64.to_le_bytes());
        buf.extend_from_slice(&1.0_f64.to_le_bytes());
        buf.extend_from_slice(&102.0_f64.to_le_bytes());
        buf.extend_from_slice(&0xFFFF_FFFF_u32.to_le_bytes());
        buf.push(1);
        buf.push(0);
        buf.push(0);

        let decoded = decode_wasm_scene_commands_with_config(
            &buf,
            &bars,
            crate::strategy::StrategyConfig::default(),
        );
        assert_eq!(decoded.objects.len(), 3);
        match &decoded.objects[0] {
            StudySceneObject::Box(bx) => {
                assert_eq!(bx.x_anchor, StudyHorizontalAnchor::RightEdgePx);
                assert_eq!(bx.top_left.timestamp_unix_nanos, 0);
                assert_eq!(bx.bottom_right.timestamp_unix_nanos, 64_500);
            }
            other => panic!("expected right-anchored box, got {other:?}"),
        }
        match &decoded.objects[1] {
            StudySceneObject::Polyline(poly) => {
                assert_eq!(poly.x_anchor, StudyHorizontalAnchor::LeftEdgePx);
                assert_eq!(poly.points[0].timestamp_unix_nanos, 0);
                assert_eq!(poly.points[1].timestamp_unix_nanos, 90_000);
            }
            other => panic!("expected left-anchored polyline, got {other:?}"),
        }
        match &decoded.objects[2] {
            StudySceneObject::Line(line) => {
                assert_eq!(line.x_anchor, StudyHorizontalAnchor::Time);
                assert_eq!(line.start.timestamp_unix_nanos, 1_000_000_000);
                assert_eq!(line.end.timestamp_unix_nanos, 2_000_000_000);
            }
            other => panic!("expected time-anchored line, got {other:?}"),
        }
    }
}
