//! Typed wire and UI contracts for the Aeris AI Assistant.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt;

/// Typed error returned by `aeris_assistant_runtime` operations.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AssistantError {
    Auth(String),
    Gateway(String),
    Validation(String),
    Cancelled,
}

impl fmt::Display for AssistantError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Auth(msg) | Self::Gateway(msg) | Self::Validation(msg) => f.write_str(msg),
            Self::Cancelled => f.write_str("Assistant request cancelled."),
        }
    }
}

impl std::error::Error for AssistantError {}

/// Model routing profile mapped by the Cloudflare AI gateway.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssistantProfile {
    /// Balanced tool-calling & terminal chat (`llama-3.3-70b-instruct-fp8-fast`).
    #[default]
    ChatTools,
    /// Ultra-fast simple command execution (`llama-4-scout-17b-16e-instruct`).
    FastTools,
    /// Aeris Rust/WASM Study Script coding & self-heal (`qwen2.5-coder-32b-instruct`).
    StudyCoder,
    /// Local crash/log diagnostics & trade review explanation (`llama-3.3-70b-instruct-fp8-fast`).
    Diagnostics,
}

/// Message role in the bounded assistant conversation.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChatRole {
    System,
    User,
    Assistant,
    Tool,
}

/// One message in the assistant conversation history.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: ChatRole,
    pub content: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCall>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

impl ChatMessage {
    #[must_use]
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: ChatRole::System,
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            name: None,
        }
    }

    #[must_use]
    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: ChatRole::User,
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            name: None,
        }
    }

    #[must_use]
    pub fn assistant(content: impl Into<String>, tool_calls: Vec<ToolCall>) -> Self {
        Self {
            role: ChatRole::Assistant,
            content: content.into(),
            tool_calls,
            tool_call_id: None,
            name: None,
        }
    }

    #[must_use]
    pub fn tool_result(
        tool_call_id: impl Into<String>,
        name: impl Into<String>,
        content: impl Into<String>,
    ) -> Self {
        Self {
            role: ChatRole::Tool,
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: Some(tool_call_id.into()),
            name: Some(name.into()),
        }
    }
}

/// JSON-schema tool definition sent to the model.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolDefinition {
    #[serde(rename = "type")]
    pub kind: String,
    pub function: ToolFunctionDefinition,
}

impl ToolDefinition {
    #[must_use]
    pub fn function(
        name: impl Into<String>,
        description: impl Into<String>,
        parameters: Value,
    ) -> Self {
        Self {
            kind: "function".to_string(),
            function: ToolFunctionDefinition {
                name: name.into(),
                description: description.into(),
                parameters,
            },
        }
    }
}

/// Function metadata inside [`ToolDefinition`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolFunctionDefinition {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

/// One tool call emitted by the model.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

/// Structured result of executing a typed tool on the desktop owner.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolExecutionResult {
    pub ok: bool,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub action_cards: Vec<ActionCard>,
}

impl ToolExecutionResult {
    #[must_use]
    pub fn ok(summary: impl Into<String>) -> Self {
        Self {
            ok: true,
            summary: summary.into(),
            payload: None,
            action_cards: Vec::new(),
        }
    }

    #[must_use]
    pub fn ok_with_payload(summary: impl Into<String>, payload: Value) -> Self {
        Self {
            ok: true,
            summary: summary.into(),
            payload: Some(payload),
            action_cards: Vec::new(),
        }
    }

    #[must_use]
    pub fn err(summary: impl Into<String>) -> Self {
        Self {
            ok: false,
            summary: summary.into(),
            payload: None,
            action_cards: Vec::new(),
        }
    }

    #[must_use]
    pub fn with_card(mut self, card: ActionCard) -> Self {
        self.action_cards.push(card);
        self
    }
}

/// Interactive action button/card rendered inside an assistant chat message.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ActionCard {
    pub title: String,
    pub description: String,
    pub button_label: String,
    pub kind: ActionCardKind,
}

/// Action triggered when the user clicks an [`ActionCard`] in chat.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ActionCardKind {
    /// Install/verify the local Aeris Rust/WASM Study Toolchain and resume the paused study prompt.
    InstallStudyToolchain { pending_prompt: String },
    /// Open a compiled custom WASM study in the Study Editor dialog.
    OpenStudyEditor { project_id: String },
    /// Remove a study from the active chart.
    RemoveStudy { study_name: String },
}

/// Per-pane non-licensed summary inside [`WorkspaceContextSnapshot`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PaneContextSnapshot {
    pub index: usize,
    pub active: bool,
    pub symbol: Option<String>,
    pub provider: Option<String>,
    pub interval: Option<String>,
    pub chart_type: Option<String>,
    pub studies: Vec<String>,
}

/// Active tab chart-sync flags inside [`WorkspaceContextSnapshot`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[allow(clippy::struct_excessive_bools)]
pub struct ChartSyncSnapshot {
    pub symbol: bool,
    pub timeframe: bool,
    pub crosshair: bool,
    pub time: bool,
}

/// Non-licensed workspace structure snapshot shared with the model for context.
///
/// Strictly excludes exchange prices, quotes, ticks, and order-book depth.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct WorkspaceContextSnapshot {
    pub active_tab_title: String,
    pub tab_titles: Vec<String>,
    pub active_pane_count: usize,
    pub active_pane_index: usize,
    pub panes: Vec<PaneContextSnapshot>,
    pub chart_sync: ChartSyncSnapshot,
    pub active_symbol: Option<String>,
    pub active_provider: Option<String>,
    pub active_interval: Option<String>,
    pub active_chart_type: Option<String>,
    pub active_studies: Vec<String>,
    pub active_theme: String,
    pub saved_layouts: Vec<String>,
    pub study_toolchain_ready: bool,
    pub study_toolchain_detail: String,
}

/// Live progress indicator shown in the side-chat panel.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AssistantStatus {
    Idle,
    Thinking,
    RunningTool(String),
    CompilingStudy { attempt: u8, max_attempts: u8 },
    InstallingToolchain,
    Streaming,
}

/// Events streamed from [`crate::AssistantService`] to the desktop UI.
#[derive(Clone, Debug, PartialEq)]
pub enum AssistantEvent {
    StatusChanged {
        request_id: u64,
        status: AssistantStatus,
    },
    TextDelta {
        request_id: u64,
        delta: String,
    },
    ToolCompleted {
        request_id: u64,
        tool_name: String,
        ok: bool,
        summary: String,
        action_cards: Vec<ActionCard>,
    },
    ActionCardEmitted {
        request_id: u64,
        card: ActionCard,
    },
    Completed {
        request_id: u64,
        final_text: String,
    },
    Failed {
        request_id: u64,
        error: String,
    },
    Cancelled {
        request_id: u64,
    },
}

const FORBIDDEN_TRADE_TOOL_TOKENS: &[&str] = &[
    "place_order",
    "modify_order",
    "cancel_order",
    "cancel_all",
    "buy_market",
    "sell_market",
    "flatten",
    "kill_switch",
    "arm_workflow",
    "submit_order",
    "execute_trade",
];

/// Defense-in-depth validator ensuring no trading execution tool is ever
/// registered or executed by the assistant.
#[must_use]
pub fn is_forbidden_trade_tool(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    FORBIDDEN_TRADE_TOOL_TOKENS
        .iter()
        .any(|token| lower.contains(token))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trade_tool_guard_blocks_all_execution_names() {
        for forbidden in [
            "place_order",
            "BUY_MARKET",
            "cancel_all_orders",
            "flatten_account",
            "trigger_kill_switch",
            "arm_workflow",
        ] {
            assert!(
                is_forbidden_trade_tool(forbidden),
                "expected {forbidden} to be blocked"
            );
        }
        assert!(!is_forbidden_trade_tool("set_timeframe"));
        assert!(!is_forbidden_trade_tool("review_trading_history"));
        assert!(!is_forbidden_trade_tool("compile_wasm_study"));
    }
}
