//! Bounded, provider-neutral AI Assistant runtime for Aeris Terminal.
//!
//! **Status: Available in codebase, currently disabled & hidden in the desktop UI.**
//! Desktop exposure is gated off via `ASSISTANT_FEATURE_ENABLED = false` in
//! `apps/desktop/src/desktop/assistant_panel.rs` (sidebar entry removed, panel and
//! prompt dispatch disabled) until a stronger model backend replaces Cloudflare
//! Workers AI.
//!
//! Owns the AI gateway client, Cognito bearer-token authentication (via
//! [`aeris_account_runtime::AccountService`]), bounded conversation turns, SSE
//! streaming, tool-call loop orchestration, and the Aeris Study Script self-heal
//! loop contract.
//!
//! This runtime never owns market, layout, or trading state and never exposes
//! any trading execution tools.

pub mod commands;
pub mod gateway;
pub mod prompts;
pub mod protocol;
pub mod service;

pub use commands::{
    AssistantCommand, ChartTypeChoice, CreateCustomStudyArgs, DeleteCustomStudyArgs, DrawingAction,
    FocusPaneArgs, InspectDiagnosticsArgs, LoadLayoutArgs, ManageDrawingsArgs, NewTabArgs,
    ReviewTradingHistoryArgs, SetChartSyncArgs, SetChartTypeArgs, SetInstrumentArgs, SetThemeArgs,
    SetTimeframeArgs, SidePanelChoice, SplitOrientation, SplitPaneArgs, StudyNameArgs,
    SwitchTabArgs, TabDirection, TogglePanelArgs, assistant_tool_definitions,
    parse_and_validate_tool_call,
};
pub use gateway::{DEFAULT_GATEWAY_URL, GatewayClient, GatewayConfig, GatewayStreamOutcome};
pub use prompts::{
    STUDY_CODER_SYSTEM_PROMPT, TERMINAL_ASSISTANT_SYSTEM_PROMPT, build_context_system_message,
};
pub use protocol::{
    ActionCard, ActionCardKind, AssistantError, AssistantEvent, AssistantProfile, AssistantStatus,
    ChartSyncSnapshot, ChatMessage, ChatRole, PaneContextSnapshot, ToolCall, ToolDefinition,
    ToolExecutionResult, ToolFunctionDefinition, WorkspaceContextSnapshot, is_forbidden_trade_tool,
};
pub use service::{
    AssistantHandle, AssistantRequest, AssistantService, ContextRefresher, MAX_HISTORY_MESSAGES,
    MAX_TOOL_STEPS, ToolExecutor,
};
