//! Desktop owner bridge for the Aeris AI Assistant.
//!
//! Dispatches validated, strictly non-trading [`AssistantCommand`]s to their
//! authoritative desktop owners (`TerminalApp`, `WorkspaceSurface`, `LayoutLibrary`,
//! `TradingService::trade_history`, `StudyProjectStore`, and `observability`),
//! and orchestrates the 1-click Study Toolchain gate and silent WASM self-heal
//! compile loop.

use super::chart_sync::ChartSyncKind;
use super::study_editor_store::{
    ParsedStudySpec, StudyProjectStore, compile_study_source_to_wasm_with_store,
    parse_study_source_spec, probe_study_dev_pack,
};
use super::workspace_surface::{IndicatorMenuEntry, OrderFlowMenuStudy};
use super::*;
use aeris_assistant_runtime::{
    ActionCard, ActionCardKind, AssistantCommand, AssistantService, AssistantStatus,
    ChartSyncSnapshot, ChartTypeChoice, ChatMessage, CreateCustomStudyArgs, DeleteCustomStudyArgs,
    DrawingAction, InspectDiagnosticsArgs, PaneContextSnapshot, ReviewTradingHistoryArgs,
    STUDY_CODER_SYSTEM_PROMPT, SidePanelChoice, SplitOrientation, TabDirection, ToolCall,
    ToolExecutionResult, WorkspaceContextSnapshot, parse_and_validate_tool_call,
};
use aeris_design_system::{AerisTheme, ThemeMode, ThemePreset};
use aeris_study_sdk::project::{StudyProject, StudyProjectManifest, StudyScriptKind};
use aeris_study_sdk::sandbox::StudySandboxLimits;
use aeris_study_sdk::toolchain::StudyDevPackStatus;
use aeris_study_sdk::wasm_runtime::CompiledWasmStudy;
use aeris_trading::TradingAccountId;
use aeris_trading_runtime::{TradeHistoryQuery, TradingService};
use std::collections::{BTreeMap, VecDeque};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

const MAX_PENDING_UI_TOOLS: usize = 16;
const UI_TOOL_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_SELF_HEAL_ATTEMPTS: u8 = 3;
const MAX_DIAGNOSTIC_TAIL_BYTES: u64 = 128 * 1024;

/// A validated tool request that must execute on the GPUI UI thread against `TerminalApp`.
#[allow(clippy::large_enum_variant)]
pub(super) enum UiToolRequest {
    Command(AssistantCommand),
    AttachWasmStudy {
        identifier: String,
        revision: u32,
        spec: ParsedStudySpec,
        wasm_bytes: Vec<u8>,
        pane_index: Option<usize>,
        all_panes: Option<bool>,
    },
    CaptureContext {
        reply: mpsc::SyncSender<WorkspaceContextSnapshot>,
    },
}

pub(super) struct PendingUiTool {
    pub(super) request: UiToolRequest,
    pub(super) reply: mpsc::SyncSender<ToolExecutionResult>,
}

/// Bounded thread-safe queue bridging background assistant tool calls to `TerminalApp`.
#[derive(Clone, Default)]
pub(super) struct AssistantUiBridge {
    pending: Arc<Mutex<VecDeque<PendingUiTool>>>,
}

impl AssistantUiBridge {
    pub(super) fn invoke(&self, request: UiToolRequest) -> ToolExecutionResult {
        let (tx, rx) = mpsc::sync_channel(1);
        {
            let Ok(mut queue) = self.pending.lock() else {
                return ToolExecutionResult::err("desktop UI bridge is unavailable");
            };
            if queue.len() >= MAX_PENDING_UI_TOOLS {
                return ToolExecutionResult::err("too many pending assistant commands; try again");
            }
            queue.push_back(PendingUiTool { request, reply: tx });
        }
        rx.recv_timeout(UI_TOOL_TIMEOUT).unwrap_or_else(|_| {
            ToolExecutionResult::err("timed out waiting for the desktop UI to apply the command")
        })
    }

    pub(super) fn capture_context(&self) -> Option<WorkspaceContextSnapshot> {
        let (ctx_tx, ctx_rx) = mpsc::sync_channel(1);
        let (ack_tx, _ack_rx) = mpsc::sync_channel(1);
        {
            let Ok(mut queue) = self.pending.lock() else {
                return None;
            };
            if queue.len() >= MAX_PENDING_UI_TOOLS {
                return None;
            }
            queue.push_back(PendingUiTool {
                request: UiToolRequest::CaptureContext { reply: ctx_tx },
                reply: ack_tx,
            });
        }
        ctx_rx.recv_timeout(Duration::from_secs(2)).ok()
    }

    pub(super) fn drain(&self) -> Vec<PendingUiTool> {
        let Ok(mut queue) = self.pending.lock() else {
            return Vec::new();
        };
        queue.drain(..).collect()
    }
}

/// Executes one model [`ToolCall`] from the assistant worker thread.
#[allow(clippy::too_many_arguments)]
pub(super) fn execute_tool_call_on_worker(
    call: &ToolCall,
    user_prompt: &str,
    assistant: &AssistantService,
    trading: &TradingService,
    account_ids: &[TradingAccountId],
    data_root: &Path,
    bridge: &AssistantUiBridge,
    cancel_flag: &AtomicBool,
    on_status: &(dyn Fn(AssistantStatus) + Send + Sync),
) -> ToolExecutionResult {
    let command = match parse_and_validate_tool_call(call) {
        Ok(cmd) => cmd,
        Err(err) => return ToolExecutionResult::err(err.to_string()),
    };

    match command {
        AssistantCommand::InspectDiagnostics(args) => execute_inspect_diagnostics(data_root, &args),
        AssistantCommand::ReviewTradingHistory(args) => {
            execute_review_trading_history(trading, account_ids, &args)
        }
        AssistantCommand::CreateCustomStudy(args) => execute_create_custom_study(
            assistant,
            data_root,
            user_prompt,
            &args,
            bridge,
            cancel_flag,
            on_status,
        ),
        AssistantCommand::DeleteCustomStudy(args) => execute_delete_custom_study(data_root, &args),
        ui_command => bridge.invoke(UiToolRequest::Command(ui_command)),
    }
}

/// Captures a non-licensed snapshot of the active Aeris workspace for the model.
pub(super) fn build_workspace_context_snapshot(
    terminal: &TerminalApp,
    cx: &App,
) -> WorkspaceContextSnapshot {
    let active_ws = terminal.tabs.active();
    let active_pane_index = active_ws.active_pane;
    let mut panes = Vec::with_capacity(active_ws.panes.len());
    for (idx, pane) in active_ws.panes.iter().enumerate() {
        let surface = pane.surface.read(cx);
        let mut p_studies: Vec<String> = surface.chart.as_ref().map_or_default(|chart| {
            chart
                .read(cx)
                .indicator_states()
                .iter()
                .map(|s| s.indicator.label().to_string())
                .collect()
        });
        for study in surface.studies.active() {
            p_studies.push(study.persisted.identifier.clone());
        }
        panes.push(PaneContextSnapshot {
            index: idx,
            active: idx == active_pane_index,
            symbol: surface.persisted_product().map(|p| p.instrument_id),
            provider: surface.persisted_product().map(|p| p.provider),
            interval: Some(surface.interval.label().to_string()),
            chart_type: surface
                .chart
                .as_ref()
                .map(|chart| format!("{:?}", chart.read(cx).chart_type())),
            studies: p_studies,
        });
    }

    let active_pane_snap = panes.get(active_pane_index);
    let active_symbol = active_pane_snap.and_then(|p| p.symbol.clone());
    let active_provider = active_pane_snap.and_then(|p| p.provider.clone());
    let active_interval = active_pane_snap.and_then(|p| p.interval.clone());
    let active_chart_type = active_pane_snap.and_then(|p| p.chart_type.clone());
    let active_studies = active_pane_snap.map_or_default(|p| p.studies.clone());

    let chart_sync = ChartSyncSnapshot {
        symbol: active_ws.chart_sync.contains(ChartSyncKind::Symbol),
        timeframe: active_ws.chart_sync.contains(ChartSyncKind::Timeframe),
        crosshair: active_ws.chart_sync.contains(ChartSyncKind::Crosshair),
        time: active_ws.chart_sync.contains(ChartSyncKind::Time),
    };

    let tab_titles = terminal.tabs.iter().map(|tab| tab.label.clone()).collect();
    let saved_layouts = terminal
        .saved
        .layouts()
        .states()
        .into_iter()
        .map(|layout| layout.name.clone())
        .collect();

    let (study_toolchain_ready, study_toolchain_detail) = match probe_study_dev_pack() {
        StudyDevPackStatus::Ready { rustc_version, .. } => (true, rustc_version),
        StudyDevPackStatus::MissingSandboxTarget {
            required_target, ..
        } => (false, format!("missing target {required_target}")),
        StudyDevPackStatus::Unavailable => (false, "rustc not installed".to_string()),
    };

    WorkspaceContextSnapshot {
        active_tab_title: active_ws.label.clone(),
        tab_titles,
        active_pane_count: active_ws.panes.len(),
        active_pane_index,
        panes,
        chart_sync,
        active_symbol,
        active_provider,
        active_interval,
        active_chart_type,
        active_studies,
        active_theme: format!("{:?} ({:?})", terminal.theme.preset, terminal.theme.mode),
        saved_layouts,
        study_toolchain_ready,
        study_toolchain_detail,
    }
}

/// Reads a bounded tail of the local Aeris diagnostic log (`logs/aeris.log`).
fn execute_inspect_diagnostics(
    data_root: &Path,
    args: &InspectDiagnosticsArgs,
) -> ToolExecutionResult {
    let log_path = data_root.join("logs").join("aeris.log");
    let max_lines = args.max_lines.unwrap_or(60).clamp(10, 200);
    let mut file = match File::open(&log_path) {
        Ok(f) => f,
        Err(err) => {
            return ToolExecutionResult::err(format!(
                "Could not open diagnostic log at {}: {err}",
                log_path.display()
            ));
        }
    };

    let len = file.metadata().map_or(0, |m| m.len());
    if len > MAX_DIAGNOSTIC_TAIL_BYTES
        && let Err(err) = file.seek(SeekFrom::Start(len - MAX_DIAGNOSTIC_TAIL_BYTES))
    {
        return ToolExecutionResult::err(format!("Failed seeking diagnostic log: {err}"));
    }
    let mut bytes = Vec::new();
    if let Err(err) = file.read_to_end(&mut bytes) {
        return ToolExecutionResult::err(format!("Failed reading diagnostic log: {err}"));
    }
    let raw = String::from_utf8_lossy(&bytes);

    let filter = args.filter.as_deref().map(str::to_ascii_lowercase);
    let mut lines: Vec<String> = raw
        .lines()
        .filter(|line| {
            filter
                .as_ref()
                .is_none_or(|needle| line.to_ascii_lowercase().contains(needle))
        })
        .map(ToString::to_string)
        .collect();
    if lines.len() > max_lines {
        let start = lines.len() - max_lines;
        lines.drain(..start);
    }

    ToolExecutionResult::ok_with_payload(
        format!("Read {} recent diagnostic log line(s).", lines.len()),
        serde_json::json!({
            "log_path": log_path.display().to_string(),
            "line_count": lines.len(),
            "lines": lines,
        }),
    )
}

/// Deterministically aggregates closed round-trip trades from `TradingService::trade_history`.
#[allow(clippy::too_many_lines, clippy::cast_precision_loss)]
fn execute_review_trading_history(
    trading: &TradingService,
    account_ids: &[TradingAccountId],
    args: &ReviewTradingHistoryArgs,
) -> ToolExecutionResult {
    if account_ids.is_empty() {
        return ToolExecutionResult::ok_with_payload(
            "No local trading accounts found.",
            serde_json::json!({ "closed_trades": 0 }),
        );
    }

    let limit = args.limit.unwrap_or(200).clamp(1, 500);
    let symbol_filter = args.symbol.as_deref().map(str::to_ascii_uppercase);

    let mut closed_trades = 0usize;
    let mut winning_trades = 0usize;
    let mut losing_trades = 0usize;
    let mut breakeven_trades = 0usize;
    let mut gross_profit = 0.0_f64;
    let mut gross_loss = 0.0_f64;
    let mut total_realized_pnl = 0.0_f64;
    let mut total_hold_seconds = 0.0_f64;
    let mut by_symbol: BTreeMap<String, (usize, usize, f64)> = BTreeMap::new();

    for account_id in account_ids {
        let Ok(page) = trading.trade_history(TradeHistoryQuery {
            account_id: account_id.clone(),
            after: None,
            limit: Some(limit),
        }) else {
            continue;
        };

        for trade in page.trades {
            if !trade.closed {
                continue;
            }
            let sym = trade.instrument_id.as_str().to_string();
            if let Some(filter) = symbol_filter.as_ref()
                && !sym.to_ascii_uppercase().contains(filter)
            {
                continue;
            }

            let pnl = trade.final_pnl.map_or(0.0, |fp| {
                (fp.units() as f64) / 10_f64.powi(i32::from(fp.scale()))
            });
            closed_trades += 1;
            total_realized_pnl += pnl;
            if pnl > 0.0 {
                winning_trades += 1;
                gross_profit += pnl;
            } else if pnl < 0.0 {
                losing_trades += 1;
                gross_loss += pnl.abs();
            } else {
                breakeven_trades += 1;
            }
            if let (Some(entry), Some(exit)) = (trade.entry, trade.exit) {
                let hold_ns = exit.last_unix_nanos.saturating_sub(entry.first_unix_nanos);
                if hold_ns > 0 {
                    total_hold_seconds += (hold_ns as f64) / 1_000_000_000.0;
                }
            }
            let entry = by_symbol.entry(sym).or_insert((0, 0, 0.0));
            entry.0 += 1;
            if pnl > 0.0 {
                entry.1 += 1;
            }
            entry.2 += pnl;
        }
    }

    let win_rate_pct = if closed_trades > 0 {
        (winning_trades as f64 / closed_trades as f64) * 100.0
    } else {
        0.0
    };
    let avg_win = if winning_trades > 0 {
        gross_profit / winning_trades as f64
    } else {
        0.0
    };
    let avg_loss = if losing_trades > 0 {
        gross_loss / losing_trades as f64
    } else {
        0.0
    };
    let profit_factor = if gross_loss > 0.0 {
        Some((gross_profit / gross_loss * 100.0).round() / 100.0)
    } else {
        None
    };
    let avg_hold_seconds = if closed_trades > 0 {
        (total_hold_seconds / closed_trades as f64).round()
    } else {
        0.0
    };

    let mut symbol_rows: Vec<_> = by_symbol
        .into_iter()
        .map(|(symbol, (count, wins, pnl))| {
            serde_json::json!({
                "symbol": symbol,
                "trades": count,
                "wins": wins,
                "win_rate_pct": if count > 0 { ((wins as f64 / count as f64) * 1000.0).round() / 10.0 } else { 0.0 },
                "realized_pnl": (pnl * 100.0).round() / 100.0,
            })
        })
        .collect();
    symbol_rows.sort_by(|a, b| {
        b["trades"]
            .as_u64()
            .unwrap_or(0)
            .cmp(&a["trades"].as_u64().unwrap_or(0))
    });
    symbol_rows.truncate(10);

    ToolExecutionResult::ok_with_payload(
        format!(
            "Computed local stats over {closed_trades} closed trade(s): win rate {win_rate_pct:.1}%, net PnL {total_realized_pnl:.2}."
        ),
        serde_json::json!({
            "closed_trades": closed_trades,
            "winning_trades": winning_trades,
            "losing_trades": losing_trades,
            "breakeven_trades": breakeven_trades,
            "win_rate_pct": (win_rate_pct * 10.0).round() / 10.0,
            "total_realized_pnl": (total_realized_pnl * 100.0).round() / 100.0,
            "gross_profit": (gross_profit * 100.0).round() / 100.0,
            "gross_loss": (gross_loss * 100.0).round() / 100.0,
            "profit_factor": profit_factor,
            "avg_win": (avg_win * 100.0).round() / 100.0,
            "avg_loss": (avg_loss * 100.0).round() / 100.0,
            "avg_hold_seconds": avg_hold_seconds,
            "by_symbol": symbol_rows,
        }),
    )
}

/// Checks the local Aeris Study Toolchain, runs the silent self-heal WASM compile
/// loop (up to 3 attempts), saves the project, and attaches it to the active chart.
#[allow(clippy::too_many_lines)]
fn execute_create_custom_study(
    assistant: &AssistantService,
    data_root: &Path,
    user_prompt: &str,
    args: &CreateCustomStudyArgs,
    bridge: &AssistantUiBridge,
    cancel_flag: &AtomicBool,
    on_status: &(dyn Fn(AssistantStatus) + Send + Sync),
) -> ToolExecutionResult {
    match probe_study_dev_pack() {
        StudyDevPackStatus::Ready { .. } => {}
        StudyDevPackStatus::MissingSandboxTarget {
            required_target, ..
        } => {
            return ToolExecutionResult::err(format!(
                "The Aeris Study Toolchain is missing the `{required_target}` WebAssembly target. Click the button below to install and verify it — I will automatically resume creating `{}` right after.",
                args.name
            ))
            .with_card(ActionCard {
                title: "Install WebAssembly Study Target".to_string(),
                description: format!("Adds `{required_target}` via rustup so Aeris can compile safe WASM indicators locally."),
                button_label: "Install & Verify Toolchain".to_string(),
                kind: ActionCardKind::InstallStudyToolchain {
                    pending_prompt: user_prompt.to_string(),
                },
            });
        }
        StudyDevPackStatus::Unavailable => {
            return ToolExecutionResult::err(format!(
                "The local Aeris Study Toolchain (`rustc` + `wasm32-unknown-unknown`) is not installed yet. Click the button below to install and verify it — I will automatically resume creating `{}` once ready.",
                args.name
            ))
            .with_card(ActionCard {
                title: "Install Aeris Study Toolchain".to_string(),
                description: "Installs the minimal Rust compiler + wasm32-unknown-unknown target locally for custom WASM indicators.".to_string(),
                button_label: "Install & Verify Toolchain".to_string(),
                kind: ActionCardKind::InstallStudyToolchain {
                    pending_prompt: user_prompt.to_string(),
                },
            });
        }
    }

    let store = StudyProjectStore::new(data_root);
    let pane_directive = if args.overlay { "price" } else { "separate" };
    let mut coder_messages = vec![
        ChatMessage::system(STUDY_CODER_SYSTEM_PROMPT),
        ChatMessage::user(format!(
            "Write a complete Aeris Study Script indicator in safe Rust.\n\
             Title directive: `// @title: {}`\n\
             Pane directive: `// @pane: {pane_directive}`\n\
             Specification: {}\n\
             Use `pub fn calculate(..., out: &mut [f64])` for 1 `// @output:` or `pub fn calculate_multi(..., outs: &mut [&mut [f64]])` for 2+ `// @output:` series.\n\
             Return ONLY a single ```rust ... ``` code block.",
            args.name, args.description
        )),
    ];

    let mut last_errors = String::new();
    let mut final_source = String::new();
    let mut compiled_artifact = None;

    for attempt in 1..=MAX_SELF_HEAL_ATTEMPTS {
        on_status(AssistantStatus::CompilingStudy {
            attempt,
            max_attempts: MAX_SELF_HEAL_ATTEMPTS,
        });
        let raw_reply = match assistant.run_study_coder_turn(&coder_messages, cancel_flag) {
            Ok(text) => text,
            Err(err) => return ToolExecutionResult::err(format!("Study coder failed: {err}")),
        };
        let source = extract_rust_code_block(&raw_reply);
        if source.trim().is_empty() {
            last_errors = "Model did not return Rust study code.".to_string();
            coder_messages.push(ChatMessage::assistant(raw_reply, Vec::new()));
            coder_messages.push(ChatMessage::user(
                "Please output ONLY valid Aeris Study Script Rust code inside a ```rust ... ``` block.",
            ));
            continue;
        }

        match compile_study_source_to_wasm_with_store(&source, Some(&store)) {
            Ok(artifact) => {
                final_source = source;
                compiled_artifact = Some(artifact);
                break;
            }
            Err(diagnostics) => {
                let formatted = diagnostics
                    .iter()
                    .take(12)
                    .map(|d| {
                        let code = d.code.as_deref().unwrap_or("ERR");
                        format!("line {}:{} [{}] {}", d.line, d.column, code, d.message)
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                last_errors.clone_from(&formatted);
                coder_messages.push(ChatMessage::assistant(
                    format!("```rust\n{source}\n```"),
                    Vec::new(),
                ));
                coder_messages.push(ChatMessage::user(format!(
                    "Compilation failed with these exact Aeris Study Compiler diagnostics:\n\
                     {formatted}\n\n\
                     Fix every error while keeping `#[forbid(unsafe_code)]` and `std`-only Aeris Study Script. \
                     Return ONLY the full corrected ```rust ... ``` block."
                )));
            }
        }
    }

    let Some(artifact) = compiled_artifact else {
        return ToolExecutionResult::err(format!(
            "Failed to compile custom study `{}` after {MAX_SELF_HEAL_ATTEMPTS} attempts.\nLast compiler diagnostics:\n{last_errors}",
            args.name
        ));
    };

    let identifier = sanitize_study_identifier(&args.name);
    let mut manifest = StudyProjectManifest::new(identifier.clone(), args.name.clone());
    manifest.kind = StudyScriptKind::Indicator;
    manifest.last_good_source_sha256 = Some(artifact.source_sha256.clone());

    let project = StudyProject {
        manifest,
        source: final_source.clone(),
        last_good_source: Some(final_source.clone()),
        diagnostics: Vec::new(),
    };
    if let Err(err) = store.save_project(&project) {
        return ToolExecutionResult::err(format!(
            "Study compiled to WASM successfully, but saving project `{identifier}` failed: {err}"
        ));
    }

    if let Err(err) =
        CompiledWasmStudy::from_bytes(&artifact.wasm_bytes, StudySandboxLimits::default())
    {
        return ToolExecutionResult::err(format!(
            "Compiled WASM validation failed for `{identifier}`: {err:?}"
        ));
    }
    let spec = parse_study_source_spec(&final_source, &args.name);

    let attach_outcome = bridge.invoke(UiToolRequest::AttachWasmStudy {
        identifier: identifier.clone(),
        revision: 1,
        spec,
        wasm_bytes: artifact.wasm_bytes.clone(),
        pane_index: args.pane_index,
        all_panes: args.all_panes,
    });

    if !attach_outcome.ok {
        return attach_outcome.with_card(ActionCard {
            title: format!("Open `{}` in Study Editor", args.name),
            description: "Saved in your local Study Library.".to_string(),
            button_label: "Open in Study Editor".to_string(),
            kind: ActionCardKind::OpenStudyEditor {
                project_id: identifier,
            },
        });
    }

    ToolExecutionResult::ok(format!(
        "Compiled `{}` to zero-authority WASM ({} bytes) and {}",
        args.name,
        artifact.wasm_bytes.len(),
        attach_outcome.summary
    ))
    .with_card(ActionCard {
        title: format!("Custom Study: {}", args.name),
        description: format!("Saved as `{identifier}` and running on your chart."),
        button_label: "Open in Study Editor".to_string(),
        kind: ActionCardKind::OpenStudyEditor {
            project_id: identifier,
        },
    })
}

fn execute_delete_custom_study(
    data_root: &Path,
    args: &DeleteCustomStudyArgs,
) -> ToolExecutionResult {
    let store = StudyProjectStore::new(data_root);
    match store.delete_project(args.project_id.trim()) {
        Ok(()) => ToolExecutionResult::ok(format!(
            "Deleted custom study `{}` from your local library.",
            args.project_id.trim()
        )),
        Err(err) => ToolExecutionResult::err(format!(
            "Could not delete custom study `{}`: {err}",
            args.project_id.trim()
        )),
    }
}

fn extract_rust_code_block(text: &str) -> String {
    if let Some(start_idx) = text.find("```rust") {
        let after = &text[start_idx + "```rust".len()..];
        if let Some(end_idx) = after.find("```") {
            return after[..end_idx].trim().to_string();
        }
    }
    if let Some(start_idx) = text.find("```") {
        let after = &text[start_idx + 3..];
        let after = after.find('\n').map_or(after, |nl| &after[nl + 1..]);
        if let Some(end_idx) = after.find("```") {
            return after[..end_idx].trim().to_string();
        }
    }
    text.trim().to_string()
}

fn sanitize_study_identifier(name: &str) -> String {
    let mut slug = String::from("ai.");
    let mut last_sep = true;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            last_sep = false;
        } else if !last_sep {
            slug.push('_');
            last_sep = true;
        }
        if slug.len() >= 48 {
            break;
        }
    }
    while slug.ends_with('_') {
        slug.pop();
    }
    if slug == "ai." {
        slug.push_str("custom_study");
    }
    slug
}

fn parse_chart_interval(raw: &str) -> Option<ChartInterval> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1s" => Some(ChartInterval::Second1),
        "5s" => Some(ChartInterval::Second5),
        "10s" => Some(ChartInterval::Second10),
        "15s" => Some(ChartInterval::Second15),
        "30s" => Some(ChartInterval::Second30),
        "45s" => Some(ChartInterval::Second45),
        "1m" | "1min" => Some(ChartInterval::Minute1),
        "2m" => Some(ChartInterval::Minute2),
        "3m" => Some(ChartInterval::Minute3),
        "5m" | "5min" => Some(ChartInterval::Minute5),
        "10m" => Some(ChartInterval::Minute10),
        "15m" | "15min" => Some(ChartInterval::Minute15),
        "30m" | "30min" => Some(ChartInterval::Minute30),
        "45m" => Some(ChartInterval::Minute45),
        "1h" | "60m" => Some(ChartInterval::Hour1),
        "2h" => Some(ChartInterval::Hour2),
        "3h" => Some(ChartInterval::Hour3),
        "4h" => Some(ChartInterval::Hour4),
        "6h" => Some(ChartInterval::Hour6),
        "8h" => Some(ChartInterval::Hour8),
        "12h" => Some(ChartInterval::Hour12),
        "1d" | "d" | "daily" => Some(ChartInterval::Day1),
        "2d" => Some(ChartInterval::Day2),
        "3d" => Some(ChartInterval::Day3),
        _ => None,
    }
}

fn parse_order_flow_study(raw: &str) -> Option<OrderFlowMenuStudy> {
    let key = raw.trim().to_ascii_lowercase();
    if key.contains("order book")
        || key.contains("orderbook")
        || key.contains("book on chart")
        || key == "dom"
        || key.contains(" dom")
        || key.starts_with("dom ")
        || key.contains("book depth")
        || key == "depth"
    {
        return Some(OrderFlowMenuStudy::OrderBookDepth);
    }
    if key.contains("heatmap") || key.contains("heat map") || key.contains("liquidity map") {
        return Some(OrderFlowMenuStudy::DepthHeatmap);
    }
    if key.contains("big trade")
        || key.contains("large trade")
        || key.contains("whale")
        || key.contains("bubble")
    {
        return Some(OrderFlowMenuStudy::BigTrades);
    }
    if key.contains("cumulative") || key == "cvd" || key.contains(" cvd") || key.starts_with("cvd ")
    {
        return Some(OrderFlowMenuStudy::CumulativeDelta);
    }
    if key.contains("delta") {
        return Some(OrderFlowMenuStudy::Delta);
    }
    if key.contains("open interest") || key == "oi" {
        return Some(OrderFlowMenuStudy::OpenInterest);
    }
    if key.contains("liquidation") || key == "liq" {
        return Some(OrderFlowMenuStudy::Liquidations);
    }
    None
}

fn resolve_indicator_entry(
    surface: &WorkspaceSurface,
    raw: &str,
) -> Option<(IndicatorMenuEntry, String)> {
    if let Some(of_study) = parse_order_flow_study(raw) {
        return Some((
            IndicatorMenuEntry::OrderFlow(of_study),
            of_study.label().to_string(),
        ));
    }
    if let Some(native) = parse_builtin_indicator(raw)
        && let Some(spec) = aeris_desktop::chart_chrome::filter_indicator_specs(native.label())
            .into_iter()
            .next()
    {
        return Some((IndicatorMenuEntry::Indicator(spec), spec.label.to_string()));
    }
    let query_key = aeris_desktop::chart_chrome::indicator_search_key(raw);
    if !query_key.is_empty() {
        if let Some(spec) = aeris_desktop::chart_chrome::filter_indicator_specs(raw)
            .into_iter()
            .next()
        {
            return Some((IndicatorMenuEntry::Indicator(spec), spec.label.to_string()));
        }
        if let Some(builtin) = BuiltinIndicator::ALL.into_iter().find(|indicator| {
            [
                indicator.identifier(),
                indicator.label(),
                indicator.parameters(),
            ]
            .into_iter()
            .any(|v| aeris_desktop::chart_chrome::indicator_search_key(v).contains(&query_key))
        }) {
            return Some((
                IndicatorMenuEntry::Builtin(builtin),
                builtin.label().to_string(),
            ));
        }
        if let Some(script) = surface.cached_user_scripts.iter().find(|m| {
            aeris_desktop::chart_chrome::indicator_search_key(&m.name).contains(&query_key)
                || aeris_desktop::chart_chrome::indicator_search_key(&m.identifier)
                    .contains(&query_key)
        }) {
            return Some((
                IndicatorMenuEntry::UserScript {
                    identifier: script.identifier.clone(),
                    name: script.name.clone(),
                    favorite: script.favorite,
                },
                script.name.clone(),
            ));
        }
    }
    None
}

fn parse_builtin_indicator(raw: &str) -> Option<ChartIndicator> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "volume" | "vol" => Some(ChartIndicator::Volume),
        "vwap" => Some(ChartIndicator::Vwap),
        "sma" | "simple moving average" => Some(ChartIndicator::Sma),
        "ema" | "exponential moving average" => Some(ChartIndicator::Ema),
        "bollinger" | "bb" | "bollinger bands" => Some(ChartIndicator::Bollinger),
        "rsi" | "relative strength index" => Some(ChartIndicator::Rsi),
        "macd" => Some(ChartIndicator::Macd),
        "stochastic" | "stoch" => Some(ChartIndicator::Stochastic),
        "atr" | "average true range" => Some(ChartIndicator::Atr),
        "volume profile" | "vp" => Some(ChartIndicator::VolumeProfile),
        "session volume profile" | "svp" => Some(ChartIndicator::SessionVolumeProfile),
        _ => None,
    }
}

impl TerminalApp {
    /// Executes one UI-thread [`UiToolRequest`] through `TerminalApp`'s real owners.
    pub(super) fn execute_assistant_ui_tool(
        &mut self,
        request: UiToolRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> ToolExecutionResult {
        match request {
            UiToolRequest::CaptureContext { reply } => {
                let snapshot = build_workspace_context_snapshot(self, cx);
                if reply.try_send(snapshot).is_err() {
                    aeris_observability::diagnostic!("assistant context capture receiver dropped");
                }
                ToolExecutionResult::ok("Captured workspace context.")
            }
            UiToolRequest::AttachWasmStudy {
                identifier,
                revision,
                spec,
                wasm_bytes,
                pane_index,
                all_panes,
            } => {
                // Refresh user-scripts cache on every pane so the new study appears
                // immediately in the Indicators menu and Study Editor.
                for pane in &self.tabs.active().panes {
                    pane.surface.update(cx, |_surface, surface_cx| {
                        WorkspaceSurface::refresh_user_scripts_cache(surface_cx);
                    });
                }
                let targets = self.resolve_target_panes(pane_index, all_panes);
                if targets.is_empty() {
                    return ToolExecutionResult::err("Requested pane_index does not exist.");
                }
                let mut attached_panes = Vec::new();
                let mut errors = Vec::new();
                for (idx, surface) in targets {
                    let compiled = match CompiledWasmStudy::from_bytes(
                        &wasm_bytes,
                        StudySandboxLimits::default(),
                    ) {
                        Ok(wasm) => wasm,
                        Err(err) => {
                            errors.push(format!("pane {idx}: WASM validation failed ({err:?})"));
                            continue;
                        }
                    };
                    let outcome = surface.update(cx, |surface, surface_cx| {
                        surface.try_attach_compiled_wasm_study_to_chart(
                            &identifier,
                            revision,
                            &spec,
                            compiled,
                            None,
                            surface_cx,
                        )
                    });
                    match outcome {
                        Ok(_) => attached_panes.push(idx),
                        Err(err) => errors.push(format!("pane {idx}: {err}")),
                    }
                }
                cx.notify();
                if attached_panes.is_empty() {
                    ToolExecutionResult::err(format!(
                        "Could not attach `{identifier}` to chart: {}",
                        errors.join("; ")
                    ))
                } else if !errors.is_empty() {
                    ToolExecutionResult::ok(format!(
                        "attached `{identifier}` to pane(s) {attached_panes:?} (skipped: {}).",
                        errors.join("; ")
                    ))
                } else {
                    ToolExecutionResult::ok(format!(
                        "attached `{identifier}` to pane(s) {attached_panes:?}."
                    ))
                }
            }
            UiToolRequest::Command(command) => self.execute_assistant_command(command, window, cx),
        }
    }

    fn resolve_target_panes(
        &mut self,
        pane_index: Option<usize>,
        all_panes: Option<bool>,
    ) -> Vec<(usize, Entity<WorkspaceSurface>)> {
        let ws = self.tabs.active_mut();
        if all_panes == Some(true) {
            return ws
                .panes
                .iter()
                .enumerate()
                .map(|(idx, p)| (idx, p.surface.clone()))
                .collect();
        }
        let idx = pane_index.unwrap_or(ws.active_pane);
        if let Some(pane) = ws.panes.get(idx) {
            ws.active_pane = idx;
            vec![(idx, pane.surface.clone())]
        } else {
            Vec::new()
        }
    }

    #[allow(clippy::too_many_lines)]
    fn execute_assistant_command(
        &mut self,
        command: AssistantCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> ToolExecutionResult {
        match command {
            AssistantCommand::SplitPane(args) => {
                match args.orientation {
                    SplitOrientation::Vertical => {
                        self.split_pane_vertical(&SplitPaneVertical, window, cx);
                    }
                    SplitOrientation::Horizontal => {
                        self.split_pane_horizontal(&SplitPaneHorizontal, window, cx);
                    }
                }
                let count = self.tabs.active().panes.len();
                let active_idx = self.tabs.active().active_pane;
                ToolExecutionResult::ok(format!(
                    "Split pane {:?}. Active tab now has {count} pane(s); active pane_index is {active_idx}.",
                    args.orientation
                ))
            }
            AssistantCommand::FocusPane(args) => {
                let count = self.tabs.active().panes.len();
                if args.pane_index >= count {
                    return ToolExecutionResult::err(format!(
                        "pane_index {} is out of range (active tab has {count} pane(s), indices 0..{}).",
                        args.pane_index,
                        count.saturating_sub(1)
                    ));
                }
                self.tabs.active_mut().active_pane = args.pane_index;
                cx.notify();
                ToolExecutionResult::ok(format!("Focused pane {}.", args.pane_index))
            }
            AssistantCommand::CloseActivePane => {
                self.close_active_pane(&ClosePane, window, cx);
                ToolExecutionResult::ok("Closed the active chart pane.")
            }
            AssistantCommand::NewTab(args) => {
                self.new_workspace(&NewWorkspace, window, cx);
                if let Some(title) = args.title.filter(|t| !t.trim().is_empty()) {
                    self.tabs.active_mut().label = title.trim().to_string();
                    cx.notify();
                }
                ToolExecutionResult::ok(format!("Created tab `{}`.", self.tabs.active().label))
            }
            AssistantCommand::SwitchTab(args) => {
                if let Some(title) = args.title.filter(|t| !t.trim().is_empty()) {
                    let needle = title.trim().to_ascii_lowercase();
                    if let Some(ws_id) = self
                        .tabs
                        .iter()
                        .find(|tab| tab.label.to_ascii_lowercase().contains(&needle))
                        .map(|tab| tab.id)
                    {
                        self.select_workspace_id(ws_id, window, cx);
                        return ToolExecutionResult::ok(format!(
                            "Switched to tab `{}`.",
                            self.tabs.active().label
                        ));
                    }
                    return ToolExecutionResult::err(format!(
                        "No workspace tab matching `{title}`."
                    ));
                }
                match args.direction.unwrap_or(TabDirection::Next) {
                    TabDirection::Next => {
                        self.select_next_workspace(&SelectNextWorkspace, window, cx);
                    }
                    TabDirection::Previous => {
                        self.select_previous_workspace(&SelectPreviousWorkspace, window, cx);
                    }
                }
                ToolExecutionResult::ok(format!("Switched to tab `{}`.", self.tabs.active().label))
            }
            AssistantCommand::CloseActiveTab => {
                self.close_active_workspace(&CloseWorkspace, window, cx);
                ToolExecutionResult::ok("Closed active workspace tab.")
            }
            AssistantCommand::SaveLayout => {
                self.execute_registered_command(
                    aeris_desktop::command_registry::CommandId::SaveLayout,
                    window,
                    cx,
                );
                ToolExecutionResult::ok("Saved the current workspace layout.")
            }
            AssistantCommand::LoadLayout(args) => {
                let needle = args.name.trim().to_ascii_lowercase();
                if let Some(layout_id) = self
                    .saved
                    .layouts()
                    .states()
                    .into_iter()
                    .find(|l| l.name.to_ascii_lowercase().contains(&needle))
                    .map(|l| l.layout_id)
                {
                    self.open_layout_from_start_page(layout_id, window, cx);
                    ToolExecutionResult::ok(format!("Opened layout matching `{}`.", args.name))
                } else {
                    ToolExecutionResult::err(format!("No saved layout matching `{}`.", args.name))
                }
            }
            AssistantCommand::ToggleLayoutAutosave => {
                self.execute_registered_command(
                    aeris_desktop::command_registry::CommandId::ToggleLayoutAutosave,
                    window,
                    cx,
                );
                ToolExecutionResult::ok("Toggled layout autosave.")
            }
            AssistantCommand::SetInstrument(args) => {
                let needle = args.symbol.trim().to_ascii_uppercase();
                let provider_filter = args.provider.as_deref().map(str::to_ascii_lowercase);
                let targets = self.resolve_target_panes(args.pane_index, args.all_panes);
                if targets.is_empty() {
                    return ToolExecutionResult::err("Requested pane_index does not exist.");
                }
                let mut switched_panes = Vec::new();
                let mut matched_symbol = None;
                for (pane_idx, surface) in targets {
                    let matched = surface.update(cx, |surface, surface_cx| {
                        let catalog = surface.symbol_entry.browser().menu_entries();
                        let found = catalog.into_iter().find_map(|entry| {
                            let sym_upper = entry.label.to_ascii_uppercase();
                            let sym_match = sym_upper == needle || sym_upper.starts_with(&needle);
                            let prov_match = provider_filter.as_ref().is_none_or(|p| {
                                entry.provider.id().to_ascii_lowercase().contains(p)
                            });
                            if !sym_match || !prov_match {
                                return None;
                            }
                            match entry.action {
                                symbol_browser::InstrumentMenuAction::Select(selection) => {
                                    Some((selection, entry.label))
                                }
                                _ => None,
                            }
                        });
                        if let Some((selection, label)) = found {
                            let selected = surface.select_instrument(
                                selection,
                                SymbolSelectionTarget::Chart,
                                surface_cx,
                            );
                            (selected, Some(label))
                        } else {
                            (false, None)
                        }
                    });
                    if let (true, Some(sym)) = matched {
                        switched_panes.push(pane_idx);
                        matched_symbol = Some(sym);
                    }
                }
                let sym_sync = self
                    .tabs
                    .active()
                    .chart_sync
                    .contains(ChartSyncKind::Symbol);
                let pane_count = self.tabs.active().panes.len();
                match matched_symbol {
                    Some(sym) => {
                        let note = if sym_sync && pane_count > 1 && args.all_panes != Some(true) {
                            " (note: symbol sync is ON, so other panes synced too; disable via set_chart_sync(symbol=false) for independent symbols)"
                        } else {
                            ""
                        };
                        ToolExecutionResult::ok(format!(
                            "Switched pane(s) {switched_panes:?} to `{sym}`{note}."
                        ))
                    }
                    None => ToolExecutionResult::err(format!(
                        "Could not find `{}` in the active symbol browser catalog.",
                        args.symbol
                    )),
                }
            }
            AssistantCommand::SetTimeframe(args) => {
                let Some(interval) = parse_chart_interval(&args.interval) else {
                    return ToolExecutionResult::err(format!(
                        "Unsupported interval `{}`. Try 1m, 5m, 15m, 30m, 1h, 4h, or 1d.",
                        args.interval
                    ));
                };
                let targets = self.resolve_target_panes(args.pane_index, args.all_panes);
                if targets.is_empty() {
                    return ToolExecutionResult::err("Requested pane_index does not exist.");
                }
                let pane_indices: Vec<usize> = targets.iter().map(|(i, _)| *i).collect();
                for (_, surface) in targets {
                    surface.update(cx, |surface, surface_cx| {
                        surface.select_interval(interval, surface_cx);
                    });
                }
                let tf_sync = self
                    .tabs
                    .active()
                    .chart_sync
                    .contains(ChartSyncKind::Timeframe);
                let pane_count = self.tabs.active().panes.len();
                let note = if tf_sync && pane_count > 1 && args.all_panes != Some(true) {
                    " (note: timeframe sync is ON, so all panes synced to this timeframe; disable it via set_chart_sync(timeframe=false) to set independent timeframes)"
                } else {
                    ""
                };
                ToolExecutionResult::ok(format!(
                    "Switched pane(s) {pane_indices:?} timeframe to {}{note}.",
                    interval.label()
                ))
            }
            AssistantCommand::SetChartType(args) => {
                let chart_type = match args.chart_type {
                    ChartTypeChoice::Candles => ChartType::Candles,
                    ChartTypeChoice::Bars => ChartType::Bars,
                    ChartTypeChoice::Line => ChartType::Line,
                    ChartTypeChoice::Area => ChartType::Area,
                    ChartTypeChoice::Baseline => ChartType::Baseline,
                    ChartTypeChoice::HeikinAshi => ChartType::HeikinAshi,
                    ChartTypeChoice::Footprint => ChartType::Footprint,
                };
                let targets = self.resolve_target_panes(args.pane_index, args.all_panes);
                if targets.is_empty() {
                    return ToolExecutionResult::err("Requested pane_index does not exist.");
                }
                let pane_indices: Vec<usize> = targets.iter().map(|(i, _)| *i).collect();
                for (_, surface) in targets {
                    surface.update(cx, |surface, surface_cx| {
                        surface.set_chart_type(chart_type, surface_cx);
                    });
                }
                ToolExecutionResult::ok(format!(
                    "Switched pane(s) {pane_indices:?} chart type to {:?}.",
                    args.chart_type
                ))
            }
            AssistantCommand::SetTheme(args) => {
                let lower = args.theme_name.trim().to_ascii_lowercase();
                let mode = if lower.contains("light") {
                    ThemeMode::Light
                } else {
                    ThemeMode::Dark
                };
                let preset = if lower.contains("normal") {
                    ThemePreset::Normal
                } else {
                    ThemePreset::Aeris
                };
                let target = AerisTheme::resolve(preset, mode);
                self.set_theme(&target, window, cx);
                ToolExecutionResult::ok(format!("Applied {preset:?} {mode:?} theme."))
            }
            AssistantCommand::SetChartSync(args) => {
                let ws = self.tabs.active_mut();
                for (setting, kind) in [
                    (args.symbol, ChartSyncKind::Symbol),
                    (args.timeframe, ChartSyncKind::Timeframe),
                    (args.crosshair, ChartSyncKind::Crosshair),
                    (args.time, ChartSyncKind::Time),
                ] {
                    if let Some(desired) = setting
                        && ws.chart_sync.contains(kind) != desired
                    {
                        ws.chart_sync = ws.chart_sync.toggled(kind);
                    }
                }
                let sync = ws.chart_sync;
                cx.notify();
                ToolExecutionResult::ok(format!(
                    "Chart sync updated: symbol={}, timeframe={}, crosshair={}, time={}.",
                    sync.contains(ChartSyncKind::Symbol),
                    sync.contains(ChartSyncKind::Timeframe),
                    sync.contains(ChartSyncKind::Crosshair),
                    sync.contains(ChartSyncKind::Time),
                ))
            }
            AssistantCommand::TogglePanel(args) => {
                let cmd_id = match args.panel {
                    SidePanelChoice::Context => {
                        aeris_desktop::command_registry::CommandId::ToggleContext
                    }
                    SidePanelChoice::OrderBook => {
                        aeris_desktop::command_registry::CommandId::ToggleOrderBook
                    }
                    SidePanelChoice::OrderEntry => {
                        aeris_desktop::command_registry::CommandId::ToggleOrderEntry
                    }
                    SidePanelChoice::TimeSales => {
                        aeris_desktop::command_registry::CommandId::ToggleTimeSales
                    }
                    SidePanelChoice::Watchlist => {
                        aeris_desktop::command_registry::CommandId::ToggleWatchlist
                    }
                };
                self.execute_registered_command(cmd_id, window, cx);
                ToolExecutionResult::ok(format!("Toggled {:?} panel.", args.panel))
            }
            AssistantCommand::AddBuiltinStudy(args) => {
                let targets = self.resolve_target_panes(args.pane_index, args.all_panes);
                if targets.is_empty() {
                    return ToolExecutionResult::err("Requested pane_index does not exist.");
                }
                let mut added_panes = Vec::new();
                let mut resolved_label = None;
                for (pane_idx, surface) in targets {
                    let result = surface.update(cx, |surface, surface_cx| {
                        let Some((entry, label)) =
                            resolve_indicator_entry(surface, &args.study_name)
                        else {
                            return (false, None);
                        };
                        let ok = surface.add_indicator_menu_entry(entry, surface_cx);
                        (ok, Some(label))
                    });
                    if let Some(label) = result.1 {
                        resolved_label = Some(label);
                    }
                    if result.0 {
                        added_panes.push(pane_idx);
                    }
                }
                if !added_panes.is_empty() {
                    let label = resolved_label.unwrap_or_else(|| args.study_name.clone());
                    ToolExecutionResult::ok(format!("Added `{label}` to pane(s) {added_panes:?}."))
                } else if let Some(label) = resolved_label {
                    ToolExecutionResult::err(format!(
                        "Matched `{label}`, but could not attach it (ensure chart market data is loaded and supported by this provider)."
                    ))
                } else {
                    ToolExecutionResult::err(format!(
                        "Unknown indicator `{}`. Supported studies include Order Book Depth (DOM), Depth Heatmap, Big Trades, Cumulative Volume Delta (CVD), Delta, Open Interest, Liquidations, Volume, VWAP, Volume Profile, Session Volume Profile, SMA, EMA, Bollinger, RSI, MACD, Stochastic, ATR, Supertrend, Ichimoku, and custom WASM studies via `create_custom_study`.",
                        args.study_name
                    ))
                }
            }
            AssistantCommand::RemoveStudy(args) => {
                let needle = args.study_name.trim().to_ascii_lowercase();
                let targets = self.resolve_target_panes(args.pane_index, args.all_panes);
                if targets.is_empty() {
                    return ToolExecutionResult::err("Requested pane_index does not exist.");
                }
                let mut removed_panes = Vec::new();
                for (pane_idx, surface) in targets {
                    let removed = surface.update(cx, |surface, surface_cx| {
                        if let Some(of_study) = parse_order_flow_study(&args.study_name)
                            && let Some(mut settings) =
                                surface.chart_order_flow_settings(surface_cx)
                        {
                            match of_study {
                                OrderFlowMenuStudy::CumulativeDelta => {
                                    settings.show_cumulative_delta = false;
                                }
                                OrderFlowMenuStudy::Delta => {
                                    settings.show_delta_histogram = false;
                                }
                                OrderFlowMenuStudy::BigTrades => {
                                    settings.big_trades = None;
                                    let ids: Vec<_> = surface
                                        .studies
                                        .active()
                                        .iter()
                                        .filter(|s| {
                                            s.persisted.identifier
                                                == aeris_study_sdk::BUILTIN_LARGE_TRADES_IDENTIFIER
                                        })
                                        .map(|s| s.study_id)
                                        .collect();
                                    for id in ids {
                                        surface.remove_runtime_study(id, surface_cx);
                                    }
                                }
                                OrderFlowMenuStudy::OrderBookDepth => {
                                    settings.order_book_depth = None;
                                }
                                OrderFlowMenuStudy::DepthHeatmap => settings.depth_heatmap = None,
                                OrderFlowMenuStudy::OpenInterest => settings.open_interest = None,
                                OrderFlowMenuStudy::Liquidations => settings.liquidations = None,
                            }
                            surface.set_chart_order_flow_settings(settings, surface_cx);
                            return true;
                        }
                        let study_id = surface
                            .studies
                            .active()
                            .iter()
                            .find(|s| {
                                s.persisted
                                    .identifier
                                    .to_ascii_lowercase()
                                    .contains(&needle)
                            })
                            .map(|s| s.study_id);
                        if let Some(study_id) = study_id {
                            surface.remove_runtime_study(study_id, surface_cx);
                            return true;
                        }
                        false
                    });
                    if removed {
                        removed_panes.push(pane_idx);
                    }
                }
                if removed_panes.is_empty() {
                    ToolExecutionResult::err(format!(
                        "No active study matching `{}` found.",
                        args.study_name
                    ))
                } else {
                    ToolExecutionResult::ok(format!(
                        "Removed `{}` from pane(s) {removed_panes:?}.",
                        args.study_name
                    ))
                }
            }
            AssistantCommand::ManageDrawings(args) => {
                let targets = self.resolve_target_panes(args.pane_index, args.all_panes);
                if targets.is_empty() {
                    return ToolExecutionResult::err("Requested pane_index does not exist.");
                }
                let pane_indices: Vec<usize> = targets.iter().map(|(i, _)| *i).collect();
                match args.action {
                    DrawingAction::ClearAll => {
                        for (_, surface) in targets {
                            surface.update(cx, |surface, surface_cx| {
                                surface.clear_drawings(surface_cx);
                            });
                        }
                        ToolExecutionResult::ok(format!(
                            "Cleared drawings on pane(s) {pane_indices:?}."
                        ))
                    }
                    DrawingAction::HideAll | DrawingAction::ShowAll => {
                        let hidden = matches!(args.action, DrawingAction::HideAll);
                        for (_, surface) in targets {
                            surface.update(cx, |surface, surface_cx| {
                                if let Some(chart) = surface.chart.clone() {
                                    chart.update(surface_cx, |chart, chart_cx| {
                                        if chart.set_drawings_hidden(hidden) {
                                            chart_cx.notify();
                                        }
                                    });
                                }
                            });
                        }
                        ToolExecutionResult::ok(format!(
                            "{} drawings on pane(s) {pane_indices:?}.",
                            if hidden { "Hid" } else { "Showed" }
                        ))
                    }
                }
            }
            AssistantCommand::InspectDiagnostics(_)
            | AssistantCommand::ReviewTradingHistory(_)
            | AssistantCommand::CreateCustomStudy(_)
            | AssistantCommand::DeleteCustomStudy(_) => {
                ToolExecutionResult::err("command is handled on the assistant worker thread")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::study_editor_store::compile_study_source_to_wasm;
    use aeris_study_sdk::StudyPaneTarget;

    #[test]
    fn study_coder_prompt_examples_compile_to_zero_authority_wasm() {
        let blocks: Vec<String> = STUDY_CODER_SYSTEM_PROMPT
            .split("```rust\n")
            .skip(1)
            .filter_map(|part| part.split("```").next())
            .filter(|code| code.contains("// @title:"))
            .map(ToString::to_string)
            .collect();
        assert_eq!(
            blocks.len(),
            2,
            "expected multi-EMA and single-RSI examples"
        );

        // Verify metadata spec parsing on both examples unconditionally (includes built-in Update mode setting).
        let multi_spec = parse_study_source_spec(&blocks[0], "Triple EMA");
        assert_eq!(multi_spec.pane, StudyPaneTarget::Price);
        assert_eq!(multi_spec.inputs.len(), 4);
        assert_eq!(multi_spec.outputs.len(), 3);

        let single_spec = parse_study_source_spec(&blocks[1], "Custom RSI");
        assert_eq!(single_spec.pane, StudyPaneTarget::Dedicated { group: 0 });
        assert_eq!(single_spec.inputs.len(), 2);
        assert_eq!(single_spec.outputs.len(), 1);

        if matches!(probe_study_dev_pack(), StudyDevPackStatus::Ready { .. }) {
            for (idx, code) in blocks.iter().enumerate() {
                let artifact = compile_study_source_to_wasm(code)
                    .unwrap_or_else(|diags| panic!("example {idx} failed to compile: {diags:?}"));
                assert_ne!(artifact.wasm_bytes.len(), 0);
            }
        }
    }
}
