//! Typed, schema-validated, strictly non-trading commands for the Aeris AI Assistant.
//!
//! Every tool exposed to the model maps 1:1 to a variant of [`AssistantCommand`].
//! Trading execution (placing/modifying/cancelling/flattening orders, arming workflows,
//! or triggering the kill switch) is structurally absent and rejected by validation.

use crate::protocol::{AssistantError, ToolCall, ToolDefinition, is_forbidden_trade_tool};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};

fn deserialize_bool_lenient<'de, D>(deserializer: D) -> Result<bool, D::Error>
where
    D: Deserializer<'de>,
{
    match Value::deserialize(deserializer)? {
        Value::Bool(b) => Ok(b),
        Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" | "on" => Ok(true),
            "false" | "0" | "no" | "off" => Ok(false),
            other => Err(serde::de::Error::custom(format!(
                "invalid boolean string `{other}`"
            ))),
        },
        Value::Number(n) => Ok(n.as_i64().unwrap_or(0) != 0),
        other => Err(serde::de::Error::custom(format!(
            "expected boolean, got {other}"
        ))),
    }
}

fn deserialize_opt_bool_lenient<'de, D>(deserializer: D) -> Result<Option<bool>, D::Error>
where
    D: Deserializer<'de>,
{
    match Option::<Value>::deserialize(deserializer)? {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(b)),
        Some(Value::String(s)) => match s.trim().to_ascii_lowercase().as_str() {
            "" => Ok(None),
            "true" | "1" | "yes" | "on" => Ok(Some(true)),
            "false" | "0" | "no" | "off" => Ok(Some(false)),
            other => Err(serde::de::Error::custom(format!(
                "invalid boolean string `{other}`"
            ))),
        },
        Some(Value::Number(n)) => Ok(Some(n.as_i64().unwrap_or(0) != 0)),
        Some(other) => Err(serde::de::Error::custom(format!(
            "expected boolean, got {other}"
        ))),
    }
}

fn deserialize_usize_lenient<'de, D>(deserializer: D) -> Result<usize, D::Error>
where
    D: Deserializer<'de>,
{
    match Value::deserialize(deserializer)? {
        Value::Number(n) => n
            .as_u64()
            .and_then(|v| usize::try_from(v).ok())
            .ok_or_else(|| serde::de::Error::custom("expected non-negative integer")),
        Value::String(s) => s
            .trim()
            .parse::<usize>()
            .map_err(|_| serde::de::Error::custom(format!("invalid integer `{s}`"))),
        other => Err(serde::de::Error::custom(format!(
            "expected integer, got {other}"
        ))),
    }
}

fn deserialize_opt_usize_lenient<'de, D>(deserializer: D) -> Result<Option<usize>, D::Error>
where
    D: Deserializer<'de>,
{
    match Option::<Value>::deserialize(deserializer)? {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n
            .as_u64()
            .and_then(|v| usize::try_from(v).ok())
            .map(Some)
            .ok_or_else(|| serde::de::Error::custom("expected non-negative integer")),
        Some(Value::String(s)) if s.trim().is_empty() => Ok(None),
        Some(Value::String(s)) => s
            .trim()
            .parse::<usize>()
            .map(Some)
            .map_err(|_| serde::de::Error::custom(format!("invalid integer `{s}`"))),
        Some(other) => Err(serde::de::Error::custom(format!(
            "expected integer, got {other}"
        ))),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SplitOrientation {
    Horizontal,
    Vertical,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TabDirection {
    Next,
    Previous,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChartTypeChoice {
    Candles,
    Bars,
    Line,
    Area,
    Baseline,
    HeikinAshi,
    Footprint,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SidePanelChoice {
    Context,
    OrderBook,
    OrderEntry,
    TimeSales,
    Watchlist,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SplitPaneArgs {
    /// Split direction: `vertical` (side-by-side) or `horizontal` (top-and-bottom).
    pub orientation: SplitOrientation,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct FocusPaneArgs {
    /// 0-based pane index in the active tab (e.g. 0 for left/first pane, 1 for second pane).
    #[serde(deserialize_with = "deserialize_usize_lenient")]
    pub pane_index: usize,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct EmptyArgs {}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct NewTabArgs {
    /// Optional tab title (e.g., "Gold", "NQ Scalping").
    #[serde(default)]
    pub title: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SwitchTabArgs {
    /// Switch relative to the active tab (`next` or `previous`).
    #[serde(default)]
    pub direction: Option<TabDirection>,
    /// Switch to a tab whose title matches this text (case-insensitive).
    #[serde(default)]
    pub title: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct LoadLayoutArgs {
    /// Name of the saved layout to open.
    pub name: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SetInstrumentArgs {
    /// Instrument symbol or ticker (e.g., "BTCUSDT.P", "ETHUSDT.P", "ES", "NQ").
    pub symbol: String,
    /// Optional provider identifier if disambiguation is needed.
    #[serde(default)]
    pub provider: Option<String>,
    /// Optional 0-based target pane index (defaults to the active pane).
    #[serde(default, deserialize_with = "deserialize_opt_usize_lenient")]
    pub pane_index: Option<usize>,
    /// Apply to every pane in the active tab when true.
    #[serde(default, deserialize_with = "deserialize_opt_bool_lenient")]
    pub all_panes: Option<bool>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SetTimeframeArgs {
    /// Chart interval such as "1m", "5m", "15m", "30m", "1h", "4h", "1d".
    pub interval: String,
    /// Optional 0-based target pane index (defaults to the active pane).
    #[serde(default, deserialize_with = "deserialize_opt_usize_lenient")]
    pub pane_index: Option<usize>,
    /// Apply to every pane in the active tab when true.
    #[serde(default, deserialize_with = "deserialize_opt_bool_lenient")]
    pub all_panes: Option<bool>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SetChartTypeArgs {
    /// Target chart series rendering style.
    pub chart_type: ChartTypeChoice,
    /// Optional 0-based target pane index (defaults to the active pane).
    #[serde(default, deserialize_with = "deserialize_opt_usize_lenient")]
    pub pane_index: Option<usize>,
    /// Apply to every pane in the active tab when true.
    #[serde(default, deserialize_with = "deserialize_opt_bool_lenient")]
    pub all_panes: Option<bool>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SetThemeArgs {
    /// Theme name (e.g., "Dark", "Light", "Normal Dark", "Aeris Dark").
    pub theme_name: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SetChartSyncArgs {
    #[serde(default, deserialize_with = "deserialize_opt_bool_lenient")]
    pub symbol: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_opt_bool_lenient")]
    pub timeframe: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_opt_bool_lenient")]
    pub crosshair: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_opt_bool_lenient")]
    pub time: Option<bool>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct TogglePanelArgs {
    /// Which workspace panel to toggle.
    pub panel: SidePanelChoice,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct StudyNameArgs {
    /// Indicator or order-flow study name (e.g., "Order Book Depth", "DOM", "Depth Heatmap", "Big Trades", "CVD", "Delta", "Open Interest", "Liquidations", "RSI", "VWAP", "EMA", "SMA", "MACD", "Supertrend", "Volume Profile").
    pub study_name: String,
    /// Optional 0-based target pane index (defaults to the active pane).
    #[serde(default, deserialize_with = "deserialize_opt_usize_lenient")]
    pub pane_index: Option<usize>,
    /// Apply to every pane in the active tab when true.
    #[serde(default, deserialize_with = "deserialize_opt_bool_lenient")]
    pub all_panes: Option<bool>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DrawingAction {
    ClearAll,
    HideAll,
    ShowAll,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ManageDrawingsArgs {
    /// Drawing action: `clear_all`, `hide_all`, or `show_all`.
    pub action: DrawingAction,
    /// Optional 0-based target pane index (defaults to active pane).
    #[serde(default, deserialize_with = "deserialize_opt_usize_lenient")]
    pub pane_index: Option<usize>,
    /// Apply to every pane in the active tab when true.
    #[serde(default, deserialize_with = "deserialize_opt_bool_lenient")]
    pub all_panes: Option<bool>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct CreateCustomStudyArgs {
    /// Human-readable indicator name (e.g., "Triple EMA 10/20/65").
    pub name: String,
    /// Detailed specification of the indicator calculation, inputs, and visuals.
    pub description: String,
    /// Whether the indicator overlays on the main price pane (`true`) or sits in a subpane (`false`).
    #[serde(default = "default_true", deserialize_with = "deserialize_bool_lenient")]
    pub overlay: bool,
    /// Optional 0-based target pane index (defaults to the active pane).
    #[serde(default, deserialize_with = "deserialize_opt_usize_lenient")]
    pub pane_index: Option<usize>,
    /// Attach to every pane in the active tab when true.
    #[serde(default, deserialize_with = "deserialize_opt_bool_lenient")]
    pub all_panes: Option<bool>,
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct DeleteCustomStudyArgs {
    /// Project ID or name of the custom WASM study to delete.
    pub project_id: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct InspectDiagnosticsArgs {
    /// Maximum number of recent diagnostic log lines to inspect (10..=200).
    #[serde(default, deserialize_with = "deserialize_opt_usize_lenient")]
    pub max_lines: Option<usize>,
    /// Optional case-insensitive filter substring (e.g., "panic", "error", "wasm").
    #[serde(default)]
    pub filter: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ReviewTradingHistoryArgs {
    /// Optional symbol filter (case-insensitive substring).
    #[serde(default)]
    pub symbol: Option<String>,
    /// Maximum number of recent fills/orders to aggregate (default 200, max 500).
    #[serde(default, deserialize_with = "deserialize_opt_usize_lenient")]
    pub limit: Option<usize>,
}

/// Validated, strictly non-trading command ready for desktop owner execution.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AssistantCommand {
    SplitPane(SplitPaneArgs),
    FocusPane(FocusPaneArgs),
    CloseActivePane,
    NewTab(NewTabArgs),
    SwitchTab(SwitchTabArgs),
    CloseActiveTab,
    SaveLayout,
    LoadLayout(LoadLayoutArgs),
    ToggleLayoutAutosave,
    SetInstrument(SetInstrumentArgs),
    SetTimeframe(SetTimeframeArgs),
    SetChartType(SetChartTypeArgs),
    SetTheme(SetThemeArgs),
    SetChartSync(SetChartSyncArgs),
    TogglePanel(TogglePanelArgs),
    AddBuiltinStudy(StudyNameArgs),
    RemoveStudy(StudyNameArgs),
    ManageDrawings(ManageDrawingsArgs),
    CreateCustomStudy(CreateCustomStudyArgs),
    DeleteCustomStudy(DeleteCustomStudyArgs),
    InspectDiagnostics(InspectDiagnosticsArgs),
    ReviewTradingHistory(ReviewTradingHistoryArgs),
}

fn empty_object_schema() -> Value {
    json!({
        "type": "object",
        "properties": {}
    })
}

/// Returns the complete, strictly non-trading tool catalog exposed to the model.
///
/// Uses flat OpenAI-style JSON schemas (zero `$schema`, `$defs`, `$ref`, or `anyOf`)
/// for fast, portable structured tool calling across model providers.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn assistant_tool_definitions() -> Vec<ToolDefinition> {
    vec![
        ToolDefinition::function(
            "split_pane",
            "Split the active chart pane vertically (side-by-side) or horizontally (top/bottom).",
            json!({
                "type": "object",
                "properties": {
                    "orientation": {
                        "type": "string",
                        "enum": ["vertical", "horizontal"],
                        "description": "Split direction: vertical (side-by-side) or horizontal (top/bottom)."
                    }
                },
                "required": ["orientation"]
            }),
        ),
        ToolDefinition::function(
            "focus_pane",
            "Focus a specific chart pane in the active tab by its 0-based pane_index.",
            json!({
                "type": "object",
                "properties": {
                    "pane_index": {
                        "type": "integer",
                        "description": "0-based pane index in the active tab."
                    }
                },
                "required": ["pane_index"]
            }),
        ),
        ToolDefinition::function(
            "close_active_pane",
            "Close the currently focused chart pane.",
            empty_object_schema(),
        ),
        ToolDefinition::function(
            "new_tab",
            "Create a new workspace tab, optionally with a custom title.",
            json!({
                "type": "object",
                "properties": {
                    "title": { "type": "string", "description": "Optional tab title." }
                }
            }),
        ),
        ToolDefinition::function(
            "switch_tab",
            "Switch to the next/previous workspace tab or a tab matching a title.",
            json!({
                "type": "object",
                "properties": {
                    "direction": { "type": "string", "enum": ["next", "previous"] },
                    "title": { "type": "string", "description": "Case-insensitive tab title." }
                }
            }),
        ),
        ToolDefinition::function(
            "close_active_tab",
            "Close the currently active workspace tab.",
            empty_object_schema(),
        ),
        ToolDefinition::function(
            "save_layout",
            "Save the current workspace layout.",
            empty_object_schema(),
        ),
        ToolDefinition::function(
            "load_layout",
            "Open a saved workspace layout by name.",
            json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Saved layout name." }
                },
                "required": ["name"]
            }),
        ),
        ToolDefinition::function(
            "toggle_layout_autosave",
            "Toggle automatic layout saving on or off for the current layout.",
            empty_object_schema(),
        ),
        ToolDefinition::function(
            "set_instrument",
            "Change a chart pane's instrument/symbol (defaults to active pane, or pass pane_index).",
            json!({
                "type": "object",
                "properties": {
                    "symbol": { "type": "string", "description": "Symbol/ticker such as BTCUSDT.P, ETHUSDT.P, ES, NQ." },
                    "provider": { "type": "string", "description": "Optional provider ID." },
                    "pane_index": { "type": "integer", "description": "Optional 0-based target pane index." },
                    "all_panes": { "type": "boolean", "description": "Apply to all panes in active tab." }
                },
                "required": ["symbol"]
            }),
        ),
        ToolDefinition::function(
            "set_timeframe",
            "Change a chart pane's timeframe interval (e.g. 1m, 5m, 15m, 1h, 4h, 1d). Turn off timeframe sync first when setting panes to different timeframes.",
            json!({
                "type": "object",
                "properties": {
                    "interval": { "type": "string", "description": "Interval such as 1m, 5m, 15m, 30m, 1h, 4h, 1d." },
                    "pane_index": { "type": "integer", "description": "Optional 0-based target pane index." },
                    "all_panes": { "type": "boolean", "description": "Apply to all panes in active tab." }
                },
                "required": ["interval"]
            }),
        ),
        ToolDefinition::function(
            "set_chart_type",
            "Change a chart pane's series type (candles, bars, line, area, baseline, heikin_ashi, footprint).",
            json!({
                "type": "object",
                "properties": {
                    "chart_type": {
                        "type": "string",
                        "enum": ["candles", "bars", "line", "area", "baseline", "heikin_ashi", "footprint"]
                    },
                    "pane_index": { "type": "integer", "description": "Optional 0-based target pane index." },
                    "all_panes": { "type": "boolean", "description": "Apply to all panes in active tab." }
                },
                "required": ["chart_type"]
            }),
        ),
        ToolDefinition::function(
            "set_theme",
            "Switch the Aeris terminal theme by name.",
            json!({
                "type": "object",
                "properties": {
                    "theme_name": { "type": "string", "description": "Theme name such as Dark or Light." }
                },
                "required": ["theme_name"]
            }),
        ),
        ToolDefinition::function(
            "set_chart_sync",
            "Enable or disable workspace tab chart sync flags (symbol, timeframe, crosshair, time).",
            json!({
                "type": "object",
                "properties": {
                    "symbol": { "type": "boolean" },
                    "timeframe": { "type": "boolean" },
                    "crosshair": { "type": "boolean" },
                    "time": { "type": "boolean" }
                }
            }),
        ),
        ToolDefinition::function(
            "toggle_panel",
            "Show or hide a workspace side panel (context, order_book, order_entry, time_sales, watchlist).",
            json!({
                "type": "object",
                "properties": {
                    "panel": {
                        "type": "string",
                        "enum": ["context", "order_book", "order_entry", "time_sales", "watchlist"]
                    }
                },
                "required": ["panel"]
            }),
        ),
        ToolDefinition::function(
            "add_builtin_study",
            "Add an Aeris indicator or order-flow study (Order Book Depth / DOM, Depth Heatmap, Big Trades, CVD, Delta, Open Interest, Liquidations, Volume, VWAP, SMA, EMA, Bollinger, RSI, MACD, Stochastic, ATR, Volume Profile, Session Volume Profile, Supertrend, Ichimoku, Keltner, Donchian, ADX, CCI, MFI, OBV, or saved custom study).",
            json!({
                "type": "object",
                "properties": {
                    "study_name": { "type": "string", "description": "Study or order-flow indicator name." },
                    "pane_index": { "type": "integer", "description": "Optional 0-based target pane index." },
                    "all_panes": { "type": "boolean", "description": "Apply to all panes in active tab." }
                },
                "required": ["study_name"]
            }),
        ),
        ToolDefinition::function(
            "remove_study",
            "Remove an order-flow study, built-in indicator, or custom study by name.",
            json!({
                "type": "object",
                "properties": {
                    "study_name": { "type": "string", "description": "Study name to remove." },
                    "pane_index": { "type": "integer", "description": "Optional 0-based target pane index." },
                    "all_panes": { "type": "boolean", "description": "Apply to all panes in active tab." }
                },
                "required": ["study_name"]
            }),
        ),
        ToolDefinition::function(
            "manage_drawings",
            "Clear, hide, or show chart drawings/annotations.",
            json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["clear_all", "hide_all", "show_all"] },
                    "pane_index": { "type": "integer", "description": "Optional 0-based target pane index." },
                    "all_panes": { "type": "boolean", "description": "Apply to all panes in active tab." }
                },
                "required": ["action"]
            }),
        ),
        ToolDefinition::function(
            "create_custom_study",
            "Write, compile to zero-authority WASM in Aeris Study Script (safe Rust), self-heal compiler errors, and attach a custom indicator (e.g. multi-EMA, custom oscillator) directly to the chart.",
            json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Human-readable indicator title (e.g. Triple EMA 10/20/65)." },
                    "description": { "type": "string", "description": "Complete specification of calculations, periods, colors, and plots." },
                    "overlay": { "type": "boolean", "description": "true to overlay on price pane, false for separate subpane." },
                    "pane_index": { "type": "integer", "description": "Optional 0-based target pane index (defaults to active pane)." },
                    "all_panes": { "type": "boolean", "description": "Attach to every pane in the active tab when true." }
                },
                "required": ["name", "description"]
            }),
        ),
        ToolDefinition::function(
            "delete_custom_study",
            "Delete a saved custom WASM study project from the local study library.",
            json!({
                "type": "object",
                "properties": {
                    "project_id": { "type": "string", "description": "Project ID or title of the custom study." }
                },
                "required": ["project_id"]
            }),
        ),
        ToolDefinition::function(
            "inspect_diagnostics",
            "Inspect recent local Aeris diagnostic and crash logs.",
            json!({
                "type": "object",
                "properties": {
                    "max_lines": { "type": "integer", "description": "Number of recent log lines (10..=200)." },
                    "filter": { "type": "string", "description": "Optional substring filter." }
                }
            }),
        ),
        ToolDefinition::function(
            "review_trading_history",
            "Compute deterministic local trading stats (fills, realized PnL, win rate, symbol breakdown). Read-only; never trades.",
            json!({
                "type": "object",
                "properties": {
                    "symbol": { "type": "string", "description": "Optional symbol substring filter." },
                    "limit": { "type": "integer", "description": "Maximum closed trades to inspect (1..=500)." }
                }
            }),
        ),
    ]
}

/// Validates and parses one model [`ToolCall`] into a typed [`AssistantCommand`].
///
/// # Errors
/// Rejects forbidden trade tools, unknown tool names, and invalid JSON arguments.
pub fn parse_and_validate_tool_call(call: &ToolCall) -> Result<AssistantCommand, AssistantError> {
    if is_forbidden_trade_tool(&call.name) {
        return Err(AssistantError::Validation(
            "I'm not going to trade — I can't place, modify, or cancel orders.".to_string(),
        ));
    }

    let args = call.arguments.clone();
    match call.name.as_str() {
        "split_pane" => serde_json::from_value(args)
            .map(AssistantCommand::SplitPane)
            .map_err(|err| AssistantError::Validation(format!("invalid split_pane arguments: {err}"))),
        "focus_pane" => serde_json::from_value(args)
            .map(AssistantCommand::FocusPane)
            .map_err(|err| AssistantError::Validation(format!("invalid focus_pane arguments: {err}"))),
        "close_active_pane" => Ok(AssistantCommand::CloseActivePane),
        "new_tab" => serde_json::from_value(args)
            .map(AssistantCommand::NewTab)
            .map_err(|err| AssistantError::Validation(format!("invalid new_tab arguments: {err}"))),
        "switch_tab" => serde_json::from_value(args)
            .map(AssistantCommand::SwitchTab)
            .map_err(|err| AssistantError::Validation(format!("invalid switch_tab arguments: {err}"))),
        "close_active_tab" => Ok(AssistantCommand::CloseActiveTab),
        "save_layout" => Ok(AssistantCommand::SaveLayout),
        "load_layout" => serde_json::from_value(args)
            .map(AssistantCommand::LoadLayout)
            .map_err(|err| AssistantError::Validation(format!("invalid load_layout arguments: {err}"))),
        "toggle_layout_autosave" => Ok(AssistantCommand::ToggleLayoutAutosave),
        "set_instrument" => {
            let parsed: SetInstrumentArgs = serde_json::from_value(args)
                .map_err(|err| AssistantError::Validation(format!("invalid set_instrument arguments: {err}")))?;
            if parsed.symbol.trim().is_empty() {
                return Err(AssistantError::Validation("symbol must not be empty".to_string()));
            }
            Ok(AssistantCommand::SetInstrument(parsed))
        }
        "set_timeframe" => {
            let parsed: SetTimeframeArgs = serde_json::from_value(args)
                .map_err(|err| AssistantError::Validation(format!("invalid set_timeframe arguments: {err}")))?;
            if parsed.interval.trim().is_empty() {
                return Err(AssistantError::Validation("interval must not be empty".to_string()));
            }
            Ok(AssistantCommand::SetTimeframe(parsed))
        }
        "set_chart_type" => serde_json::from_value(args)
            .map(AssistantCommand::SetChartType)
            .map_err(|err| AssistantError::Validation(format!("invalid set_chart_type arguments: {err}"))),
        "set_theme" => {
            let parsed: SetThemeArgs = serde_json::from_value(args)
                .map_err(|err| AssistantError::Validation(format!("invalid set_theme arguments: {err}")))?;
            if parsed.theme_name.trim().is_empty() {
                return Err(AssistantError::Validation("theme_name must not be empty".to_string()));
            }
            Ok(AssistantCommand::SetTheme(parsed))
        }
        "set_chart_sync" => serde_json::from_value(args)
            .map(AssistantCommand::SetChartSync)
            .map_err(|err| AssistantError::Validation(format!("invalid set_chart_sync arguments: {err}"))),
        "toggle_panel" => serde_json::from_value(args)
            .map(AssistantCommand::TogglePanel)
            .map_err(|err| AssistantError::Validation(format!("invalid toggle_panel arguments: {err}"))),
        "add_builtin_study" => {
            let parsed: StudyNameArgs = serde_json::from_value(args)
                .map_err(|err| AssistantError::Validation(format!("invalid add_builtin_study arguments: {err}")))?;
            if parsed.study_name.trim().is_empty() {
                return Err(AssistantError::Validation("study_name must not be empty".to_string()));
            }
            Ok(AssistantCommand::AddBuiltinStudy(parsed))
        }
        "remove_study" => {
            let parsed: StudyNameArgs = serde_json::from_value(args)
                .map_err(|err| AssistantError::Validation(format!("invalid remove_study arguments: {err}")))?;
            if parsed.study_name.trim().is_empty() {
                return Err(AssistantError::Validation("study_name must not be empty".to_string()));
            }
            Ok(AssistantCommand::RemoveStudy(parsed))
        }
        "manage_drawings" => serde_json::from_value(args)
            .map(AssistantCommand::ManageDrawings)
            .map_err(|err| AssistantError::Validation(format!("invalid manage_drawings arguments: {err}"))),
        "create_custom_study" => {
            let parsed: CreateCustomStudyArgs = serde_json::from_value(args)
                .map_err(|err| AssistantError::Validation(format!("invalid create_custom_study arguments: {err}")))?;
            if parsed.name.trim().is_empty() || parsed.description.trim().is_empty() {
                return Err(AssistantError::Validation("name and description must not be empty".to_string()));
            }
            Ok(AssistantCommand::CreateCustomStudy(parsed))
        }
        "delete_custom_study" => {
            let parsed: DeleteCustomStudyArgs = serde_json::from_value(args)
                .map_err(|err| AssistantError::Validation(format!("invalid delete_custom_study arguments: {err}")))?;
            if parsed.project_id.trim().is_empty() {
                return Err(AssistantError::Validation("project_id must not be empty".to_string()));
            }
            Ok(AssistantCommand::DeleteCustomStudy(parsed))
        }
        "inspect_diagnostics" => serde_json::from_value(args)
            .map(AssistantCommand::InspectDiagnostics)
            .map_err(|err| AssistantError::Validation(format!("invalid inspect_diagnostics arguments: {err}"))),
        "review_trading_history" => serde_json::from_value(args)
            .map(AssistantCommand::ReviewTradingHistory)
            .map_err(|err| AssistantError::Validation(format!("invalid review_trading_history arguments: {err}"))),
        unknown => Err(AssistantError::Validation(format!("unknown assistant tool: {unknown}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_catalog_contains_zero_trading_tools_and_uses_flat_schemas() {
        let tools = assistant_tool_definitions();
        assert!(!tools.is_empty());
        for tool in &tools {
            assert!(
                !is_forbidden_trade_tool(&tool.function.name),
                "forbidden trade tool leaked into catalog: {}",
                tool.function.name
            );
            let raw = serde_json::to_string(&tool.function.parameters).expect("schema serializes");
            for banned in ["$schema", "$defs", "$ref", "anyOf"] {
                assert!(
                    !raw.contains(banned),
                    "tool `{}` schema contains Draft-2020-12 `{banned}` that stalls Workers AI: {raw}",
                    tool.function.name
                );
            }
        }
    }

    #[test]
    fn validator_rejects_trading_calls_and_coerces_string_booleans_and_indices() {
        let trade_call = ToolCall {
            id: "c1".into(),
            name: "place_order".into(),
            arguments: serde_json::json!({"side": "buy", "qty": 1}),
        };
        let err = parse_and_validate_tool_call(&trade_call)
            .unwrap_err()
            .to_string();
        assert!(err.contains("not going to trade"));

        let study_call = ToolCall {
            id: "c2".into(),
            name: "create_custom_study".into(),
            arguments: serde_json::json!({
                "name": "Triple EMA",
                "description": "Plots 10, 20, and 65 EMAs",
                "overlay": "true"
            }),
        };
        assert_eq!(
            parse_and_validate_tool_call(&study_call).expect("lenient bool parses"),
            AssistantCommand::CreateCustomStudy(CreateCustomStudyArgs {
                name: "Triple EMA".into(),
                description: "Plots 10, 20, and 65 EMAs".into(),
                overlay: true,
                pane_index: None,
                all_panes: None,
            })
        );

        let tf_call = ToolCall {
            id: "c3".into(),
            name: "set_timeframe".into(),
            arguments: serde_json::json!({"interval": "5m", "pane_index": "1"}),
        };
        assert_eq!(
            parse_and_validate_tool_call(&tf_call).expect("lenient pane_index parses"),
            AssistantCommand::SetTimeframe(SetTimeframeArgs {
                interval: "5m".into(),
                pane_index: Some(1),
                all_panes: None,
            })
        );

        let sync_call = ToolCall {
            id: "c4".into(),
            name: "set_chart_sync".into(),
            arguments: serde_json::json!({"timeframe": "false"}),
        };
        assert_eq!(
            parse_and_validate_tool_call(&sync_call).expect("lenient sync bool parses"),
            AssistantCommand::SetChartSync(SetChartSyncArgs {
                symbol: None,
                timeframe: Some(false),
                crosshair: None,
                time: None,
            })
        );
    }
}
