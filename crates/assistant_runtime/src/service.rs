//! Bounded in-process AI Assistant session service.

use crate::gateway::{GatewayClient, GatewayConfig};
use crate::prompts::{TERMINAL_ASSISTANT_SYSTEM_PROMPT, build_context_system_message};
use crate::protocol::{
    AssistantError, AssistantEvent, AssistantProfile, AssistantStatus, ChatMessage, ToolCall,
    ToolDefinition, ToolExecutionResult, WorkspaceContextSnapshot, is_forbidden_trade_tool,
};
use aeris_account_runtime::AccountService;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// Maximum tool-call iterations per user prompt.
pub const MAX_TOOL_STEPS: usize = 8;
/// Maximum retained conversation turns in memory.
pub const MAX_HISTORY_MESSAGES: usize = 24;
/// Maximum buffered UI events before dropping oldest.
const MAX_PENDING_EVENTS: usize = 512;

/// Callback implemented by the desktop owner to execute a validated tool call.
pub type ToolExecutor = Arc<dyn Fn(&ToolCall) -> ToolExecutionResult + Send + Sync>;

/// Callback to capture a fresh non-licensed workspace context snapshot between tool steps.
pub type ContextRefresher = Arc<dyn Fn() -> Option<WorkspaceContextSnapshot> + Send + Sync>;

/// Input for one user prompt submitted to [`AssistantService`].
#[derive(Clone)]
pub struct AssistantRequest {
    pub prompt: String,
    pub profile: AssistantProfile,
    pub context: WorkspaceContextSnapshot,
    pub refresh_context: Option<ContextRefresher>,
    pub tools: Vec<ToolDefinition>,
    pub executor: ToolExecutor,
    pub wake_ui: Arc<dyn Fn() + Send + Sync>,
}

/// Cloneable handle owned by `DesktopServices` for the Aeris AI Assistant.
#[derive(Clone)]
pub struct AssistantService {
    inner: Arc<ServiceInner>,
}

/// Alias for desktop handle clarity.
pub type AssistantHandle = AssistantService;

struct ServiceInner {
    account: AccountService,
    gateway: GatewayClient,
    next_request_id: AtomicU64,
    active_cancel: Mutex<Option<(u64, Arc<AtomicBool>)>>,
    history: Mutex<Vec<ChatMessage>>,
    events: Mutex<VecDeque<AssistantEvent>>,
}

impl AssistantService {
    #[must_use]
    pub fn new(account: AccountService, config: GatewayConfig) -> Self {
        Self {
            inner: Arc::new(ServiceInner {
                account,
                gateway: GatewayClient::new(config),
                next_request_id: AtomicU64::new(1),
                active_cancel: Mutex::new(None),
                history: Mutex::new(Vec::new()),
                events: Mutex::new(VecDeque::with_capacity(64)),
            }),
        }
    }

    /// Submits a new user prompt on a dedicated background thread, cancelling
    /// any prior in-flight request.
    #[must_use]
    pub fn submit(&self, request: AssistantRequest) -> u64 {
        let request_id = self.inner.next_request_id.fetch_add(1, Ordering::Relaxed);
        let cancel_flag = Arc::new(AtomicBool::new(false));
        if let Ok(mut active) = self.inner.active_cancel.lock()
            && let Some((_, prev)) = active.replace((request_id, Arc::clone(&cancel_flag)))
        {
            prev.store(true, Ordering::Relaxed);
        }

        let inner = Arc::clone(&self.inner);
        let wake = Arc::clone(&request.wake_ui);
        let wake_err = Arc::clone(&request.wake_ui);
        let inner_err = Arc::clone(&self.inner);
        if let Err(err) = std::thread::Builder::new()
            .name(format!("aeris-assistant-{request_id}"))
            .spawn(move || {
                run_turn(&inner, request_id, request, &cancel_flag);
                (wake)();
            })
        {
            push_event(
                &inner_err,
                &wake_err,
                AssistantEvent::Failed {
                    request_id,
                    error: format!("failed to start assistant worker thread: {err}"),
                },
            );
        }

        request_id
    }

    /// Cancels the currently active assistant request, if any.
    pub fn cancel_active(&self) {
        if let Ok(active) = self.inner.active_cancel.lock()
            && let Some((_, flag)) = active.as_ref()
        {
            flag.store(true, Ordering::Relaxed);
        }
    }

    /// Clears the in-memory conversation history.
    pub fn clear_history(&self) {
        self.cancel_active();
        if let Ok(mut history) = self.inner.history.lock() {
            history.clear();
        }
    }

    /// Drains all pending [`AssistantEvent`]s for the GPUI view.
    #[must_use]
    pub fn drain_events(&self) -> Vec<AssistantEvent> {
        let Ok(mut queue) = self.inner.events.lock() else {
            return Vec::new();
        };
        queue.drain(..).collect()
    }

    /// Runs a single non-streaming coder completion (used by the silent WASM
    /// study self-heal loop on a background worker thread).
    ///
    /// # Errors
    /// Returns an error if authentication or the gateway call fails.
    pub fn run_study_coder_turn(
        &self,
        messages: &[ChatMessage],
        cancel_flag: &AtomicBool,
    ) -> Result<String, AssistantError> {
        let token = self
            .inner
            .account
            .bearer_token()
            .map_err(|err| AssistantError::Auth(err.to_string()))?;
        let outcome = self.inner.gateway.stream_chat(
            token.as_str(),
            AssistantProfile::StudyCoder,
            messages,
            &[],
            4096,
            cancel_flag,
            |_| {},
        )?;
        if outcome.cancelled {
            return Err(AssistantError::Cancelled);
        }
        Ok(outcome.text)
    }
}

fn push_event(inner: &ServiceInner, wake: &Arc<dyn Fn() + Send + Sync>, event: AssistantEvent) {
    if let Ok(mut queue) = inner.events.lock() {
        while queue.len() >= MAX_PENDING_EVENTS {
            queue.pop_front();
        }
        queue.push_back(event);
    }
    (wake)();
}

#[allow(clippy::too_many_lines)]
fn run_turn(
    inner: &ServiceInner,
    request_id: u64,
    request: AssistantRequest,
    cancel_flag: &AtomicBool,
) {
    push_event(
        inner,
        &request.wake_ui,
        AssistantEvent::StatusChanged {
            request_id,
            status: AssistantStatus::Thinking,
        },
    );

    // Filter out any forbidden trade tool as a hard structural guard.
    let safe_tools: Vec<ToolDefinition> = request
        .tools
        .into_iter()
        .filter(|tool| !is_forbidden_trade_tool(&tool.function.name))
        .collect();

    let token = match inner.account.bearer_token() {
        Ok(token) => token,
        Err(err) => {
            push_event(
                inner,
                &request.wake_ui,
                AssistantEvent::Failed {
                    request_id,
                    error: err.to_string(),
                },
            );
            return;
        }
    };

    let mut messages = Vec::with_capacity(MAX_HISTORY_MESSAGES + 4);
    messages.push(ChatMessage::system(TERMINAL_ASSISTANT_SYSTEM_PROMPT));
    messages.push(ChatMessage::system(build_context_system_message(
        &request.context,
    )));
    if let Ok(history) = inner.history.lock() {
        messages.extend(history.iter().cloned());
    }
    let user_msg = ChatMessage::user(request.prompt.clone());
    messages.push(user_msg.clone());

    let mut final_text = String::new();
    let mut executed_summaries: Vec<String> = Vec::new();
    let mut completed_steps = 0usize;
    let mut seen_tool_signatures: std::collections::HashSet<String> =
        std::collections::HashSet::new();
    let mut force_final_text_only = false;

    while completed_steps < MAX_TOOL_STEPS {
        if cancel_flag.load(Ordering::Relaxed) {
            push_event(
                inner,
                &request.wake_ui,
                AssistantEvent::Cancelled { request_id },
            );
            return;
        }

        let wake_delta = Arc::clone(&request.wake_ui);
        let active_tools: &[ToolDefinition] = if force_final_text_only {
            &[]
        } else {
            &safe_tools
        };
        let outcome = inner.gateway.stream_chat(
            token.as_str(),
            request.profile,
            &messages,
            active_tools,
            1536,
            cancel_flag,
            |delta| {
                push_event(
                    inner,
                    &wake_delta,
                    AssistantEvent::TextDelta {
                        request_id,
                        delta: delta.to_string(),
                    },
                );
            },
        );

        let outcome = match outcome {
            Ok(outcome) => outcome,
            Err(err) => {
                push_event(
                    inner,
                    &request.wake_ui,
                    AssistantEvent::Failed {
                        request_id,
                        error: err.to_string(),
                    },
                );
                return;
            }
        };

        if outcome.cancelled {
            push_event(
                inner,
                &request.wake_ui,
                AssistantEvent::Cancelled { request_id },
            );
            return;
        }

        if !outcome.text.is_empty() {
            if !final_text.is_empty() {
                final_text.push('\n');
            }
            final_text.push_str(&outcome.text);
        }

        if outcome.tool_calls.is_empty() || force_final_text_only {
            break;
        }

        // Deduplicate identical (name, arguments) calls within and across steps to prevent loops.
        let mut fresh_calls = Vec::new();
        for call in &outcome.tool_calls {
            let sig = format!(
                "{}:{}",
                call.name,
                serde_json::to_string(&call.arguments).unwrap_or_default()
            );
            if seen_tool_signatures.insert(sig) {
                fresh_calls.push(call.clone());
            }
        }
        if fresh_calls.is_empty() {
            force_final_text_only = true;
            completed_steps += 1;
            continue;
        }

        messages.push(ChatMessage::assistant(
            outcome.text.clone(),
            fresh_calls.clone(),
        ));

        for call in &fresh_calls {
            if cancel_flag.load(Ordering::Relaxed) {
                push_event(
                    inner,
                    &request.wake_ui,
                    AssistantEvent::Cancelled { request_id },
                );
                return;
            }

            let result = if is_forbidden_trade_tool(&call.name) {
                ToolExecutionResult::err(
                    "I'm not going to trade — I can't place, modify, or cancel orders.",
                )
            } else {
                push_event(
                    inner,
                    &request.wake_ui,
                    AssistantEvent::StatusChanged {
                        request_id,
                        status: AssistantStatus::RunningTool(call.name.clone()),
                    },
                );
                (request.executor)(call)
            };

            push_event(
                inner,
                &request.wake_ui,
                AssistantEvent::ToolCompleted {
                    request_id,
                    tool_name: call.name.clone(),
                    ok: result.ok,
                    summary: result.summary.clone(),
                    action_cards: result.action_cards.clone(),
                },
            );
            if !result.summary.trim().is_empty() {
                executed_summaries.push(result.summary.clone());
            }

            let serialized_result = serde_json::to_string(&result)
                .unwrap_or_else(|_| format!(r#"{{"ok":{},"summary":"done"}}"#, result.ok));
            messages.push(ChatMessage::tool_result(
                call.id.clone(),
                call.name.clone(),
                serialized_result,
            ));
        }

        completed_steps += 1;
        if let Some(refresher) = request.refresh_context.as_ref()
            && let Some(fresh_ctx) = (refresher)()
            && messages.len() > 1
        {
            messages[1] = ChatMessage::system(build_context_system_message(&fresh_ctx));
        }
        push_event(
            inner,
            &request.wake_ui,
            AssistantEvent::StatusChanged {
                request_id,
                status: AssistantStatus::Thinking,
            },
        );
    }

    if final_text.trim().is_empty() && !executed_summaries.is_empty() {
        final_text = executed_summaries.join(" ");
        push_event(
            inner,
            &request.wake_ui,
            AssistantEvent::TextDelta {
                request_id,
                delta: final_text.clone(),
            },
        );
    }

    if let Ok(mut history) = inner.history.lock() {
        history.push(user_msg);
        history.push(ChatMessage::assistant(final_text.clone(), Vec::new()));
        while history.len() > MAX_HISTORY_MESSAGES {
            history.remove(0);
        }
    }

    push_event(
        inner,
        &request.wake_ui,
        AssistantEvent::Completed {
            request_id,
            final_text,
        },
    );
}
