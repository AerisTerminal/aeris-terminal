//! Native GPUI right-side AI Assistant chat panel.
//!
//! **Status: Available in codebase, currently disabled & hidden in the desktop UI.**
//! The sidebar rail entry and docked panel are gated off by [`ASSISTANT_FEATURE_ENABLED`]
//! (`false`) until a model backend is configured.
//!
//! Styled strictly with `CSS.md` tokens and `native_ui` components. Owns only
//! presentation state (transcript rows, input field, scroll handle, active
//! toolchain-install future) while `aeris_assistant_runtime::AssistantService`
//! owns the network session and `TerminalApp` / `WorkspaceSurface` own every
//! terminal action.

use super::assistant_executor::{
    AssistantUiBridge, build_workspace_context_snapshot, execute_tool_call_on_worker,
};
use super::native_ui::button::{Button, ButtonSize, ButtonVariant, close_button};
use super::native_ui::input::{Input, InputEvent, InputState};
use super::native_ui::theme::platform_border_width;
use super::side_panel_dock::SIDE_PANEL_HEADER_HEIGHT;
use super::study_editor_store::{
    install_rust_dev_pack, install_wasm_sandbox_target, probe_study_dev_pack,
};
use super::*;
use aeris_assistant_runtime::{
    ActionCard, ActionCardKind, AssistantEvent, AssistantProfile, AssistantRequest,
    AssistantStatus, assistant_tool_definitions,
};
use aeris_design_system::RadiusToken;
use aeris_study_sdk::toolchain::StudyDevPackStatus;
use gpui::{Animation, AnimationExt, Focusable, FontWeight, ScrollHandle, Subscription};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Master desktop UI gate for the native Aeris AI Assistant.
///
/// The assistant runtime (`aeris_assistant_runtime`), typed non-trading executor,
/// WASM Study Script compile loop, and GPUI panel remain available in the codebase,
/// but the sidebar toggle and docked panel are intentionally hidden and disabled
/// until a model backend is configured.
pub(super) const ASSISTANT_FEATURE_ENABLED: bool = false;

pub(super) const ASSISTANT_PANEL_DEFAULT_WIDTH: f32 = 360.0;
const ASSISTANT_PANEL_MIN_WIDTH: f32 = 280.0;
const ASSISTANT_PANEL_MAX_WIDTH: f32 = 640.0;
const ASSISTANT_RESIZE_HANDLE_SIZE: f32 = 6.0;
const MAX_DISPLAY_MESSAGES: usize = 80;

#[derive(Clone)]
pub(super) struct AssistantWidthDrag;

impl Render for AssistantWidthDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size(px(1.0)).opacity(0.0)
    }
}

#[derive(Clone, Debug)]
struct DisplayToolRun {
    tool_name: String,
    ok: bool,
    summary: String,
}

#[derive(Clone, Debug)]
struct DisplayChatMessage {
    is_user: bool,
    text: String,
    tool_runs: Vec<DisplayToolRun>,
    action_cards: Vec<ActionCard>,
    is_error: bool,
}

#[derive(Clone, Debug)]
struct ToolchainInstallOutcome {
    ready: bool,
    detail: String,
    pending_prompt: String,
}

/// Presentation state for the docked right-side AI Assistant panel on `TerminalApp`.
pub(super) struct AssistantPanelState {
    pub(super) open: bool,
    pub(super) width: f32,
    input: Option<Entity<InputState>>,
    _input_subscription: Option<Subscription>,
    scroll: ScrollHandle,
    messages: Vec<DisplayChatMessage>,
    status: AssistantStatus,
    active_request_id: Option<u64>,
    ui_bridge: AssistantUiBridge,
    live_status_override: Arc<Mutex<Option<AssistantStatus>>>,
    toolchain_install_result: Arc<Mutex<Option<ToolchainInstallOutcome>>>,
    toolchain_installing: bool,
    poll_running: bool,
}

impl AssistantPanelState {
    pub(super) fn new() -> Self {
        Self {
            open: false,
            width: ASSISTANT_PANEL_DEFAULT_WIDTH,
            input: None,
            _input_subscription: None,
            scroll: ScrollHandle::new(),
            messages: vec![DisplayChatMessage {
                is_user: false,
                text: "Hi! I'm the Aeris AI Assistant. I can organize tabs & layouts, switch charts/timeframes/themes, manage built-in indicators, code & compile custom Aeris Rust/WASM studies, inspect local logs, and review your local trade stats. I never place, modify, or cancel orders.".to_string(),
                tool_runs: Vec::new(),
                action_cards: Vec::new(),
                is_error: false,
            }],
            status: AssistantStatus::Idle,
            active_request_id: None,
            ui_bridge: AssistantUiBridge::default(),
            live_status_override: Arc::new(Mutex::new(None)),
            toolchain_install_result: Arc::new(Mutex::new(None)),
            toolchain_installing: false,
            poll_running: false,
        }
    }

    pub(super) fn is_busy(&self) -> bool {
        self.active_request_id.is_some() || self.toolchain_installing
    }

    #[allow(clippy::used_underscore_binding)]
    fn ensure_input(
        &mut self,
        window: &mut Window,
        cx: &mut Context<TerminalApp>,
    ) -> Entity<InputState> {
        if let Some(input) = self.input.as_ref() {
            return input.clone();
        }
        let input =
            cx.new(|input_cx| InputState::new(window, input_cx).placeholder("Ask Aeris AI..."));
        let subscription = cx.subscribe_in(
            &input,
            window,
            |terminal, _, event: &InputEvent, window, cx| {
                if matches!(
                    event,
                    InputEvent::PressEnter {
                        secondary: false,
                        ..
                    }
                ) {
                    terminal.submit_assistant_input(window, cx);
                }
            },
        );
        self.input = Some(input.clone());
        self._input_subscription = Some(subscription);
        input
    }
}

impl TerminalApp {
    pub(super) fn toggle_assistant_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !ASSISTANT_FEATURE_ENABLED {
            self.assistant.open = false;
            return;
        }
        self.assistant.open = !self.assistant.open;
        if self.assistant.open {
            let input = self.assistant.ensure_input(window, cx);
            input.update(cx, |input, input_cx| {
                input.focus_handle(input_cx).focus(window, input_cx);
            });
        }
        cx.notify();
    }

    pub(super) fn set_assistant_width(&mut self, width: f32, cx: &mut Context<Self>) {
        let clamped = width.clamp(ASSISTANT_PANEL_MIN_WIDTH, ASSISTANT_PANEL_MAX_WIDTH);
        if (self.assistant.width - clamped).abs() >= 0.5 {
            self.assistant.width = clamped;
            cx.notify();
        }
    }

    pub(super) fn clear_assistant_chat(&mut self, cx: &mut Context<Self>) {
        self.lifecycle.assistant().clear_history();
        self.assistant.active_request_id = None;
        self.assistant.status = AssistantStatus::Idle;
        self.assistant.messages.clear();
        cx.notify();
    }

    pub(super) fn cancel_assistant_request(&mut self, cx: &mut Context<Self>) {
        self.lifecycle.assistant().cancel_active();
        self.assistant.active_request_id = None;
        self.assistant.status = AssistantStatus::Idle;
        cx.notify();
    }

    pub(super) fn submit_assistant_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = self.assistant.input.clone() else {
            return;
        };
        let prompt = input.read(cx).value().trim().to_string();
        if prompt.is_empty() {
            return;
        }
        input.update(cx, |input, input_cx| {
            input.set_value("", window, input_cx);
        });
        self.submit_assistant_prompt(prompt, window, cx);
    }

    pub(super) fn submit_assistant_prompt(
        &mut self,
        prompt: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !ASSISTANT_FEATURE_ENABLED || prompt.trim().is_empty() {
            return;
        }
        self.assistant.messages.push(DisplayChatMessage {
            is_user: true,
            text: prompt.clone(),
            tool_runs: Vec::new(),
            action_cards: Vec::new(),
            is_error: false,
        });
        self.assistant.messages.push(DisplayChatMessage {
            is_user: false,
            text: String::new(),
            tool_runs: Vec::new(),
            action_cards: Vec::new(),
            is_error: false,
        });
        while self.assistant.messages.len() > MAX_DISPLAY_MESSAGES {
            self.assistant.messages.remove(0);
        }

        let context = build_workspace_context_snapshot(self, cx);
        let tools = assistant_tool_definitions();
        let assistant_service = self.lifecycle.assistant().clone();
        let trading_service = self.lifecycle.trading().clone();
        let account_ids: Vec<_> = self
            .services
            .trading_store()
            .read(cx)
            .current()
            .map_or_default(|ws| ws.accounts.iter().map(|a| a.id.clone()).collect());
        let data_root = self.lifecycle.persistence().data_root().to_path_buf();
        let bridge = self.assistant.ui_bridge.clone();
        let bridge_for_context = bridge.clone();
        let status_override = Arc::clone(&self.assistant.live_status_override);
        let prompt_for_tools = prompt.clone();
        let assistant_for_tools = assistant_service.clone();

        let executor = Arc::new(move |call: &aeris_assistant_runtime::ToolCall| {
            let cancel_flag = AtomicBool::new(false);
            let status_slot = Arc::clone(&status_override);
            let on_status = move |status: AssistantStatus| {
                if let Ok(mut guard) = status_slot.lock() {
                    *guard = Some(status);
                }
            };
            execute_tool_call_on_worker(
                call,
                &prompt_for_tools,
                &assistant_for_tools,
                &trading_service,
                &account_ids,
                &data_root,
                &bridge,
                &cancel_flag,
                &on_status,
            )
        });

        let refresh_context = Arc::new(move || bridge_for_context.capture_context());

        let request_id = assistant_service.submit(AssistantRequest {
            prompt,
            profile: AssistantProfile::ChatTools,
            context,
            refresh_context: Some(refresh_context),
            tools,
            executor,
            wake_ui: Arc::new(|| {}),
        });

        self.assistant.active_request_id = Some(request_id);
        self.assistant.status = AssistantStatus::Thinking;
        self.assistant.scroll.scroll_to_bottom();
        self.ensure_assistant_poller(window, cx);
        cx.notify();
    }

    #[allow(clippy::too_many_lines)]
    pub(super) fn trigger_assistant_action_card(
        &mut self,
        kind: ActionCardKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match kind {
            ActionCardKind::InstallStudyToolchain { pending_prompt } => {
                if self.assistant.toolchain_installing {
                    return;
                }
                self.assistant.toolchain_installing = true;
                self.assistant.status = AssistantStatus::InstallingToolchain;
                let result_slot = Arc::clone(&self.assistant.toolchain_install_result);
                if let Err(err) = std::thread::Builder::new()
                    .name("aeris-ai-toolchain-install".to_string())
                    .spawn(move || {
                        let outcome = match probe_study_dev_pack() {
                            StudyDevPackStatus::Ready { rustc_version, .. } => {
                                ToolchainInstallOutcome {
                                    ready: true,
                                    detail: format!(
                                        "Study Toolchain already ready ({rustc_version})."
                                    ),
                                    pending_prompt,
                                }
                            }
                            StudyDevPackStatus::MissingSandboxTarget { .. } => {
                                match install_wasm_sandbox_target() {
                                    Ok(StudyDevPackStatus::Ready { rustc_version, .. }) => {
                                        ToolchainInstallOutcome {
                                            ready: true,
                                            detail: format!(
                                                "Installed wasm32-unknown-unknown ({rustc_version}). Resuming your study..."
                                            ),
                                            pending_prompt,
                                        }
                                    }
                                    Ok(other) => ToolchainInstallOutcome {
                                        ready: false,
                                        detail: format!(
                                            "Target install finished, but status is {other:?}."
                                        ),
                                        pending_prompt,
                                    },
                                    Err(err) => ToolchainInstallOutcome {
                                        ready: false,
                                        detail: err,
                                        pending_prompt,
                                    },
                                }
                            }
                            StudyDevPackStatus::Unavailable => match install_rust_dev_pack() {
                                Ok(StudyDevPackStatus::Ready { rustc_version, .. }) => {
                                    ToolchainInstallOutcome {
                                        ready: true,
                                        detail: format!(
                                            "Installed Aeris Study Toolchain ({rustc_version}). Resuming your study..."
                                        ),
                                        pending_prompt,
                                    }
                                }
                                Ok(other) => ToolchainInstallOutcome {
                                    ready: false,
                                    detail: format!(
                                        "Toolchain install finished, but status is {other:?}."
                                    ),
                                    pending_prompt,
                                },
                                Err(err) => ToolchainInstallOutcome {
                                    ready: false,
                                    detail: err,
                                    pending_prompt,
                                },
                            },
                        };
                        if let Ok(mut guard) = result_slot.lock() {
                            *guard = Some(outcome);
                        }
                    })
                {
                    self.assistant.toolchain_installing = false;
                    self.assistant.status = AssistantStatus::Idle;
                    self.assistant.messages.push(DisplayChatMessage {
                        is_user: false,
                        text: format!("Failed to start toolchain installer thread: {err}"),
                        tool_runs: Vec::new(),
                        action_cards: Vec::new(),
                        is_error: true,
                    });
                }
                self.ensure_assistant_poller(window, cx);
                cx.notify();
            }
            ActionCardKind::OpenStudyEditor { project_id } => {
                if self.study_editor.is_none() {
                    self.toggle_study_editor_panel(window, cx);
                }
                self.select_study_editor_project(project_id, window, cx);
            }
            ActionCardKind::RemoveStudy { study_name } => {
                let outcome = self.execute_assistant_ui_tool(
                    super::assistant_executor::UiToolRequest::Command(
                        aeris_assistant_runtime::AssistantCommand::RemoveStudy(
                            aeris_assistant_runtime::StudyNameArgs {
                                study_name,
                                pane_index: None,
                                all_panes: None,
                            },
                        ),
                    ),
                    window,
                    cx,
                );
                self.assistant.messages.push(DisplayChatMessage {
                    is_user: false,
                    text: outcome.summary,
                    tool_runs: Vec::new(),
                    action_cards: Vec::new(),
                    is_error: !outcome.ok,
                });
                cx.notify();
            }
        }
    }

    fn ensure_assistant_poller(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.assistant.poll_running {
            return;
        }
        self.assistant.poll_running = true;
        cx.spawn_in(window, async move |terminal, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(32))
                    .await;
                let keep_polling = terminal
                    .update_in(cx, |terminal, window, cx| {
                        terminal.drain_assistant_events(window, cx);
                        let busy = terminal.assistant.is_busy();
                        if !busy {
                            terminal.assistant.poll_running = false;
                        }
                        busy
                    })
                    .unwrap_or(false);
                if !keep_polling {
                    break;
                }
            }
        })
        .detach();
    }

    #[allow(clippy::too_many_lines)]
    pub(super) fn drain_assistant_events(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut changed = false;

        let ui_tools = self.assistant.ui_bridge.drain();
        for pending in ui_tools {
            let result = self.execute_assistant_ui_tool(pending.request, window, cx);
            if pending.reply.try_send(result).is_err() {
                aeris_observability::diagnostic!("assistant UI tool reply receiver dropped");
            }
            changed = true;
        }

        if let Ok(mut slot) = self.assistant.live_status_override.lock()
            && let Some(status) = slot.take()
        {
            self.assistant.status = status;
            changed = true;
        }

        let events = self.lifecycle.assistant().drain_events();
        for event in events {
            changed = true;
            match event {
                AssistantEvent::StatusChanged { request_id, status }
                    if self.assistant.active_request_id == Some(request_id) =>
                {
                    self.assistant.status = status;
                }
                AssistantEvent::TextDelta { request_id, delta }
                    if self.assistant.active_request_id == Some(request_id) =>
                {
                    self.assistant.status = AssistantStatus::Streaming;
                    if let Some(last) = self.assistant.messages.last_mut().filter(|m| !m.is_user) {
                        last.text.push_str(&delta);
                    }
                    self.assistant.scroll.scroll_to_bottom();
                }
                AssistantEvent::ToolCompleted {
                    request_id,
                    tool_name,
                    ok,
                    summary,
                    action_cards,
                } if self.assistant.active_request_id == Some(request_id) => {
                    if let Some(last) = self.assistant.messages.last_mut().filter(|m| !m.is_user) {
                        last.tool_runs.push(DisplayToolRun {
                            tool_name,
                            ok,
                            summary,
                        });
                        last.action_cards.extend(action_cards);
                    }
                    self.assistant.scroll.scroll_to_bottom();
                }
                AssistantEvent::ActionCardEmitted { request_id, card }
                    if self.assistant.active_request_id == Some(request_id) =>
                {
                    if let Some(last) = self.assistant.messages.last_mut().filter(|m| !m.is_user) {
                        last.action_cards.push(card);
                    }
                }
                AssistantEvent::Completed {
                    request_id,
                    final_text,
                } if self.assistant.active_request_id == Some(request_id) => {
                    if let Some(last) = self.assistant.messages.last_mut().filter(|m| !m.is_user)
                        && last.text.is_empty()
                    {
                        last.text = final_text;
                    }
                    self.assistant.active_request_id = None;
                    self.assistant.status = AssistantStatus::Idle;
                    self.assistant.scroll.scroll_to_bottom();
                }
                AssistantEvent::Failed { request_id, error }
                    if self.assistant.active_request_id == Some(request_id) =>
                {
                    if let Some(last) = self.assistant.messages.last_mut().filter(|m| !m.is_user) {
                        last.text = error;
                        last.is_error = true;
                    }
                    self.assistant.active_request_id = None;
                    self.assistant.status = AssistantStatus::Idle;
                    self.assistant.scroll.scroll_to_bottom();
                }
                AssistantEvent::Cancelled { request_id }
                    if self.assistant.active_request_id == Some(request_id) =>
                {
                    self.assistant.active_request_id = None;
                    self.assistant.status = AssistantStatus::Idle;
                }
                _ => {}
            }
        }

        let finished_install = self
            .assistant
            .toolchain_install_result
            .lock()
            .ok()
            .and_then(|mut guard| guard.take());
        if let Some(outcome) = finished_install {
            self.assistant.toolchain_installing = false;
            self.assistant.status = AssistantStatus::Idle;
            self.assistant.messages.push(DisplayChatMessage {
                is_user: false,
                text: outcome.detail,
                tool_runs: Vec::new(),
                action_cards: Vec::new(),
                is_error: !outcome.ready,
            });
            changed = true;
            if outcome.ready && !outcome.pending_prompt.trim().is_empty() {
                self.submit_assistant_prompt(outcome.pending_prompt, window, cx);
            }
        }

        if changed {
            cx.notify();
        }
    }
}

fn status_label(status: &AssistantStatus) -> Option<String> {
    match status {
        AssistantStatus::Idle => None,
        AssistantStatus::Thinking => Some("Thinking...".to_string()),
        AssistantStatus::RunningTool(name) => Some(format!("Running {name}...")),
        AssistantStatus::CompilingStudy {
            attempt,
            max_attempts,
        } => Some(format!("Compiling study ({attempt}/{max_attempts})...")),
        AssistantStatus::InstallingToolchain => Some("Installing Study Toolchain...".to_string()),
        AssistantStatus::Streaming => Some("Streaming...".to_string()),
    }
}

fn thinking_bubble(label: String, theme: &AerisTheme) -> impl IntoElement + use<> {
    let colors = theme.colors;
    let border_w = platform_border_width(theme);
    let radius_default = px(f32::from(RadiusToken::Default.logical_pixels()));
    let radius_full = px(f32::from(RadiusToken::Full.logical_pixels()));
    let dot_color = gpui_color(colors.primary);

    let dot = |phase: f32, id: &'static str| {
        div()
            .size(px(6.0))
            .rounded(radius_full)
            .bg(dot_color)
            .with_animation(
                id,
                Animation::new(Duration::from_millis(1050)).repeat(),
                move |el, delta| {
                    let wave = ((delta + phase) % 1.0 * std::f32::consts::TAU).sin();
                    let opacity = 0.3 + 0.7 * f32::midpoint(wave, 1.0);
                    el.opacity(opacity)
                },
            )
    };

    div()
        .px_3()
        .py_2()
        .rounded(radius_default)
        .bg(gpui_color(colors.surface_secondary))
        .border(border_w)
        .border_color(gpui_color(colors.border_subtle))
        .flex()
        .items_center()
        .gap_2()
        .child(
            div()
                .flex()
                .items_center()
                .gap_1()
                .child(dot(0.0, "assistant_think_dot_0"))
                .child(dot(0.33, "assistant_think_dot_1"))
                .child(dot(0.66, "assistant_think_dot_2")),
        )
        .child(
            div()
                .text_xs()
                .text_color(gpui_color(colors.text_secondary))
                .child(label),
        )
}

/// Renders the docked right-side AI Assistant chat panel using `CSS.md` tokens.
#[allow(clippy::too_many_lines)]
pub(super) fn assistant_docked_panel(
    terminal: &Entity<TerminalApp>,
    state: &AssistantPanelState,
    theme: &AerisTheme,
) -> impl IntoElement + use<> {
    let colors = theme.colors;
    let border_w = platform_border_width(theme);
    let radius_default = px(f32::from(RadiusToken::Default.logical_pixels()));
    let radius_sm = px(f32::from(RadiusToken::Sm.logical_pixels()));

    let clear_terminal = terminal.clone();
    let close_terminal = terminal.clone();
    let send_terminal = terminal.clone();
    let cancel_terminal = terminal.clone();
    let is_busy = state.is_busy();
    let active_status = status_label(&state.status);

    let header = div()
        .flex_none()
        .h(px(SIDE_PANEL_HEADER_HEIGHT))
        .px_2()
        .flex()
        .items_center()
        .justify_between()
        .border_b(border_w)
        .border_color(gpui_color(colors.border))
        .child(
            div()
                .flex()
                .items_center()
                .gap_1p5()
                .child(super::terminal_chrome::assistant_glyph(px(16.0)))
                .child(
                    div()
                        .text_xs()
                        .text_color(gpui_color(colors.text_secondary))
                        .child("AERIS AI"),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_1()
                .child(
                    Button::new("assistant_clear_chat", theme)
                        .variant(ButtonVariant::Ghost)
                        .button_size(ButtonSize::Sm)
                        .round()
                        .icon(header_icon(HugeIcon::Trash))
                        .aria_label("Clear chat")
                        .tooltip(
                            TooltipSpec::new("Clear chat", theme).show_delay(TOOLTIP_OPEN_DELAY),
                        )
                        .on_click(move |_, _, cx| {
                            clear_terminal.update(cx, |terminal, terminal_cx| {
                                terminal.clear_assistant_chat(terminal_cx);
                            });
                        }),
                )
                .child(chrome_tooltip(
                    "close_assistant_panel",
                    tr!(panels::CLOSE_SIDE_PANEL),
                    close_button("close_assistant_panel", theme, move |window, cx| {
                        close_terminal.update(cx, |terminal, terminal_cx| {
                            terminal.toggle_assistant_panel(window, terminal_cx);
                        });
                    }),
                    theme,
                )),
        );

    let mut message_list = div()
        .id("assistant_chat_scroll")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .track_scroll(&state.scroll)
        .p_3()
        .flex()
        .flex_col()
        .gap_3();

    for (idx, msg) in state.messages.iter().enumerate() {
        let is_last_assistant = !msg.is_user && idx + 1 == state.messages.len();
        let mut bubble = div()
            .w_full()
            .flex()
            .flex_col()
            .gap_1()
            .when(msg.is_user, gpui::Styled::items_end)
            .when(!msg.is_user, gpui::Styled::items_start);

        if !msg.text.is_empty() {
            let (bg, border, text_color) = if msg.is_user {
                (
                    gpui_color(colors.surface_secondary),
                    gpui_color(colors.border_secondary),
                    gpui_color(colors.text_default),
                )
            } else if msg.is_error {
                (
                    gpui_color(colors.negative_subtle),
                    gpui_color(colors.border_subtle),
                    gpui_color(colors.text_negative),
                )
            } else {
                (
                    gpui_color(colors.surface),
                    gpui_color(colors.border_subtle),
                    gpui_color(colors.text_default),
                )
            };

            bubble = bubble.child(
                div()
                    .max_w_full()
                    .px_3()
                    .py_2()
                    .rounded(radius_default)
                    .bg(bg)
                    .border(border_w)
                    .border_color(border)
                    .text_sm()
                    .text_color(text_color)
                    .child(msg.text.clone()),
            );
        }

        for tool in &msg.tool_runs {
            let badge_color = if tool.ok {
                gpui_color(colors.text_secondary)
            } else {
                gpui_color(colors.text_negative)
            };
            bubble = bubble.child(
                div()
                    .w_full()
                    .px_2()
                    .py_1()
                    .rounded(radius_sm)
                    .bg(gpui_color(colors.surface_secondary))
                    .border(border_w)
                    .border_color(gpui_color(colors.border_subtle))
                    .text_xs()
                    .text_color(badge_color)
                    .child(format!("{}: {}", tool.tool_name, tool.summary)),
            );
        }

        if is_last_assistant && is_busy {
            let label = active_status
                .clone()
                .unwrap_or_else(|| "Thinking...".to_string());
            bubble = bubble.child(thinking_bubble(label, theme));
        }

        for (card_idx, card) in msg.action_cards.iter().enumerate() {
            let card_terminal = terminal.clone();
            let card_kind = card.kind.clone();
            bubble = bubble.child(
                div()
                    .w_full()
                    .p_2()
                    .rounded(radius_default)
                    .bg(gpui_color(colors.surface_secondary))
                    .border(border_w)
                    .border_color(gpui_color(colors.border_secondary))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::BOLD)
                            .text_color(gpui_color(colors.text_default))
                            .child(card.title.clone()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(gpui_color(colors.text_secondary))
                            .child(card.description.clone()),
                    )
                    .child(
                        Button::new(("assistant_action_card", idx * 32 + card_idx), theme)
                            .variant(ButtonVariant::Primary)
                            .button_size(ButtonSize::Sm)
                            .label(card.button_label.clone())
                            .on_click(move |_, window, cx| {
                                card_terminal.update(cx, |terminal, terminal_cx| {
                                    terminal.trigger_assistant_action_card(
                                        card_kind.clone(),
                                        window,
                                        terminal_cx,
                                    );
                                });
                            }),
                    ),
            );
        }

        message_list = message_list.child(bubble);
    }

    let action_button = if is_busy {
        Button::new("assistant_cancel_btn", theme)
            .variant(ButtonVariant::Destructive)
            .button_size(ButtonSize::Lg)
            .round()
            .icon(header_icon(HugeIcon::StopSquare))
            .aria_label("Stop")
            .tooltip(TooltipSpec::new("Stop", theme).show_delay(TOOLTIP_OPEN_DELAY))
            .on_click(move |_, _, cx| {
                cancel_terminal.update(cx, |terminal, terminal_cx| {
                    terminal.cancel_assistant_request(terminal_cx);
                });
            })
    } else {
        Button::new("assistant_send_btn", theme)
            .variant(ButtonVariant::Primary)
            .button_size(ButtonSize::Lg)
            .round()
            .icon(header_icon(HugeIcon::ArrowUp))
            .aria_label("Send")
            .tooltip(TooltipSpec::new("Send", theme).show_delay(TOOLTIP_OPEN_DELAY))
            .on_click(move |_, window, cx| {
                send_terminal.update(cx, |terminal, terminal_cx| {
                    terminal.submit_assistant_input(window, terminal_cx);
                });
            })
    };

    let paste_input = state.input.clone();
    let composer = div()
        .flex_none()
        .px_3()
        .py_2p5()
        .border_t(border_w)
        .border_color(gpui_color(colors.border))
        .flex()
        .items_center()
        .gap_2()
        .on_key_down(move |event, window, cx| {
            let ks = &event.keystroke;
            let is_paste = (ks.modifiers.control && ks.key.eq_ignore_ascii_case("v"))
                || (ks.modifiers.shift && ks.key.eq_ignore_ascii_case("insert"));
            if is_paste
                && let Some(input) = paste_input.as_ref()
                && let Some(item) = cx.read_from_clipboard()
                && let Some(text) = item.text()
                && !text.is_empty()
            {
                input.update(cx, |state, input_cx| {
                    state.insert(&text, window, input_cx);
                });
                cx.stop_propagation();
            }
        })
        .when_some(state.input.as_ref(), |row, input| {
            row.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h(px(36.0))
                    .child(Input::new(input).platform(theme).rounded_full().flex_1()),
            )
        })
        .child(action_button);

    let resize_accent = gpui_color(colors.primary);
    let resize_handle = div()
        .id("assistant_width_handle")
        .group("assistant_resize_x")
        .absolute()
        .occlude()
        .top_0()
        .bottom_0()
        .left_0()
        .w(px(ASSISTANT_RESIZE_HANDLE_SIZE))
        .cursor_col_resize()
        .on_drag(AssistantWidthDrag, |drag, _, _, cx| {
            cx.new(|_| drag.clone())
        })
        .child(
            div()
                .w(px(2.0))
                .h_full()
                .group_hover("assistant_resize_x", move |style| style.bg(resize_accent)),
        );

    div()
        .relative()
        .flex_none()
        .h_full()
        .w(px(state.width))
        .bg(gpui_color(colors.surface))
        .border_l(border_w)
        .border_color(gpui_color(colors.border))
        .flex()
        .flex_col()
        .overflow_hidden()
        .child(header)
        .child(message_list)
        .child(composer)
        .child(resize_handle)
        .children(panel_corners(theme, PanelEdges::INNER))
}
