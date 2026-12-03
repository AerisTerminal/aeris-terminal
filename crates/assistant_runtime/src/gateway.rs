//! HTTPS SSE client for the Aeris AI gateway.

use crate::protocol::{AssistantError, AssistantProfile, ChatMessage, ToolCall, ToolDefinition};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::{BufRead, BufReader};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Default AI gateway endpoint (empty while the assistant backend is unconfigured).
pub const DEFAULT_GATEWAY_URL: &str = "";

const REQUEST_TIMEOUT: Duration = Duration::from_secs(45);
const MAX_SSE_LINE_BYTES: usize = 64 * 1024;
const MAX_ACCUMULATED_TEXT_BYTES: usize = 128 * 1024;

/// Configuration for [`GatewayClient`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GatewayConfig {
    pub base_url: String,
    pub timeout: Duration,
}

impl Default for GatewayConfig {
    fn default() -> Self {
        let base_url = std::env::var("AERIS_AI_GATEWAY_URL")
            .ok()
            .filter(|v| v.starts_with("https://") || v.starts_with("http://127.0.0.1"))
            .unwrap_or_else(|| DEFAULT_GATEWAY_URL.to_string());
        Self {
            base_url,
            timeout: REQUEST_TIMEOUT,
        }
    }
}

/// Completed outcome of one gateway model invocation.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GatewayStreamOutcome {
    pub text: String,
    pub tool_calls: Vec<ToolCall>,
    pub cancelled: bool,
}

#[derive(Serialize)]
struct GatewayRequest<'a> {
    profile: AssistantProfile,
    messages: Vec<WireMessage<'a>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tools: Vec<&'a ToolDefinition>,
    stream: bool,
    max_tokens: u32,
}

#[derive(Serialize)]
struct WireToolCall<'a> {
    id: &'a str,
    #[serde(rename = "type")]
    kind: &'static str,
    function: WireToolCallFunction<'a>,
}

#[derive(Serialize)]
struct WireToolCallFunction<'a> {
    name: &'a str,
    arguments: String,
}

#[derive(Serialize)]
struct WireMessage<'a> {
    role: &'static str,
    content: &'a str,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tool_calls: Vec<WireToolCall<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_call_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<&'a str>,
}

/// Stateless HTTPS client targeting a configured Aeris AI gateway.
#[derive(Clone)]
pub struct GatewayClient {
    config: GatewayConfig,
    agent: ureq::Agent,
}

impl GatewayClient {
    #[must_use]
    pub fn new(config: GatewayConfig) -> Self {
        let agent_config = ureq::Agent::config_builder()
            .https_only(!config.base_url.starts_with("http://127.0.0.1"))
            .max_redirects(0)
            .timeout_connect(Some(Duration::from_secs(10)))
            .timeout_recv_response(Some(config.timeout))
            .timeout_recv_body(Some(Duration::from_secs(90)))
            .http_status_as_error(false)
            .build();
        Self {
            config,
            agent: ureq::Agent::new_with_config(agent_config),
        }
    }

    /// Streams one chat/tool-calling turn from the configured AI gateway.
    ///
    /// # Errors
    /// Returns an actionable, token-redacted error string on missing configuration,
    /// transport, auth, rate-limit, or protocol failure.
    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    pub fn stream_chat<F>(
        &self,
        bearer_token: &str,
        profile: AssistantProfile,
        messages: &[ChatMessage],
        tools: &[ToolDefinition],
        max_tokens: u32,
        cancel_flag: &AtomicBool,
        mut on_delta: F,
    ) -> Result<GatewayStreamOutcome, AssistantError>
    where
        F: FnMut(&str),
    {
        let base = self.config.base_url.trim_end_matches('/');
        if base.is_empty() {
            return Err(AssistantError::Gateway(
                "AI Assistant backend is not configured.".to_string(),
            ));
        }
        let endpoint = format!("{base}/v1/chat");
        let wire_messages = messages
            .iter()
            .map(|msg| WireMessage {
                role: match msg.role {
                    crate::protocol::ChatRole::System => "system",
                    crate::protocol::ChatRole::User => "user",
                    crate::protocol::ChatRole::Assistant => "assistant",
                    crate::protocol::ChatRole::Tool => "tool",
                },
                content: msg.content.as_str(),
                tool_calls: msg
                    .tool_calls
                    .iter()
                    .map(|tc| WireToolCall {
                        id: tc.id.as_str(),
                        kind: "function",
                        function: WireToolCallFunction {
                            name: tc.name.as_str(),
                            arguments: serde_json::to_string(&tc.arguments)
                                .unwrap_or_else(|_| "{}".to_string()),
                        },
                    })
                    .collect(),
                tool_call_id: msg.tool_call_id.as_deref(),
                name: msg.name.as_deref(),
            })
            .collect();

        let payload = GatewayRequest {
            profile,
            messages: wire_messages,
            tools: tools.iter().collect(),
            stream: true,
            max_tokens,
        };

        let mut response = self
            .agent
            .post(&endpoint)
            .header("Authorization", &format!("Bearer {bearer_token}"))
            .header("Accept", "text/event-stream")
            .send_json(&payload)
            .map_err(|err| AssistantError::Gateway(format!("AI gateway request failed: {err}")))?;

        let status = response.status().as_u16();
        if status == 401 {
            return Err(AssistantError::Auth(
                "Authentication failed with the Aeris AI gateway. Please sign in again."
                    .to_string(),
            ));
        }
        if status == 429 {
            return Err(AssistantError::Gateway(
                "AI Assistant rate limit reached. Please wait a moment and try again.".to_string(),
            ));
        }
        if !(200..300).contains(&status) {
            let detail = response
                .body_mut()
                .with_config()
                .limit(4096)
                .read_to_string()
                .unwrap_or_default();
            return Err(AssistantError::Gateway(format!(
                "AI gateway returned HTTP {status}: {detail}"
            )));
        }

        let content_type = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();

        if !content_type.contains("text/event-stream") {
            let body = response
                .body_mut()
                .with_config()
                .limit(MAX_ACCUMULATED_TEXT_BYTES as u64)
                .read_to_string()
                .map_err(|err| {
                    AssistantError::Gateway(format!("failed reading AI gateway response: {err}"))
                })?;
            return parse_non_streaming_json(&body, &mut on_delta);
        }

        let reader = BufReader::new(response.into_body().into_reader());
        let mut outcome = GatewayStreamOutcome::default();
        let mut partial_tools: Vec<PartialToolCall> = Vec::new();
        let mut line = String::new();
        let mut reader = reader;

        loop {
            if cancel_flag.load(Ordering::Relaxed) {
                outcome.cancelled = true;
                return Ok(outcome);
            }
            line.clear();
            let read = reader
                .read_line(&mut line)
                .map_err(|err| AssistantError::Gateway(format!("AI stream interrupted: {err}")))?;
            if read == 0 {
                break;
            }
            if line.len() > MAX_SSE_LINE_BYTES {
                return Err(AssistantError::Gateway(
                    "AI stream chunk exceeded size bound".to_string(),
                ));
            }
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with(':') {
                continue;
            }
            let Some(data) = trimmed.strip_prefix("data:") else {
                continue;
            };
            let data = data.trim();
            if data == "[DONE]" {
                break;
            }
            if let Ok(chunk) = serde_json::from_str::<Value>(data) {
                apply_sse_chunk(&chunk, &mut outcome, &mut partial_tools, &mut on_delta);
                if outcome.text.len() >= MAX_ACCUMULATED_TEXT_BYTES {
                    break;
                }
            }
        }

        finalize_partial_tools(partial_tools, &mut outcome.tool_calls);
        Ok(outcome)
    }
}

#[derive(Default)]
struct PartialToolCall {
    id: String,
    name: String,
    arguments_buf: String,
}

fn apply_sse_chunk<F: FnMut(&str)>(
    chunk: &Value,
    outcome: &mut GatewayStreamOutcome,
    partial_tools: &mut Vec<PartialToolCall>,
    on_delta: &mut F,
) {
    // Prefer OpenAI-compatible `choices` when present; fall back to Workers AI
    // native `response` / `tool_calls` so dual-format chunks never emit twice.
    if let Some(choices) = chunk.get("choices").and_then(Value::as_array) {
        for choice in choices {
            if let Some(delta) = choice.get("delta") {
                if let Some(text) = delta.get("content").and_then(Value::as_str)
                    && !text.is_empty()
                {
                    outcome.text.push_str(text);
                    on_delta(text);
                }
                if let Some(tc_deltas) = delta.get("tool_calls").and_then(Value::as_array) {
                    for tc in tc_deltas {
                        let idx =
                            usize::try_from(tc.get("index").and_then(Value::as_u64).unwrap_or(0))
                                .unwrap_or(usize::MAX);
                        if idx >= 16 {
                            continue;
                        }
                        while partial_tools.len() <= idx {
                            partial_tools.push(PartialToolCall::default());
                        }
                        let slot = &mut partial_tools[idx];
                        if let Some(id) = tc.get("id").and_then(Value::as_str) {
                            slot.id = id.to_string();
                        }
                        if let Some(func) = tc.get("function") {
                            if let Some(name) = func.get("name").and_then(Value::as_str) {
                                slot.name.push_str(name);
                            }
                            if let Some(args) = func.get("arguments").and_then(Value::as_str) {
                                slot.arguments_buf.push_str(args);
                            }
                        }
                    }
                }
            }
        }
        return;
    }

    if let Some(delta) = chunk.get("response").and_then(Value::as_str)
        && !delta.is_empty()
    {
        outcome.text.push_str(delta);
        on_delta(delta);
    }
    if let Some(calls) = chunk.get("tool_calls").and_then(Value::as_array) {
        for (idx, call) in calls.iter().enumerate() {
            if let Some(parsed) = parse_direct_tool_call(call, idx) {
                outcome.tool_calls.push(parsed);
            }
        }
    }
}

fn finalize_partial_tools(partials: Vec<PartialToolCall>, out: &mut Vec<ToolCall>) {
    for (idx, partial) in partials.into_iter().enumerate() {
        if partial.name.trim().is_empty() {
            continue;
        }
        let arguments = serde_json::from_str::<Value>(&partial.arguments_buf)
            .unwrap_or_else(|_| Value::Object(serde_json::Map::new()));
        let id = if partial.id.is_empty() {
            format!("call_{idx}")
        } else {
            partial.id
        };
        out.push(ToolCall {
            id,
            name: partial.name,
            arguments,
        });
    }
}

fn parse_direct_tool_call(call: &Value, idx: usize) -> Option<ToolCall> {
    let id = call
        .get("id")
        .and_then(Value::as_str)
        .map_or_else(|| format!("call_{idx}"), ToString::to_string);

    if let Some(func) = call.get("function") {
        let name = func.get("name").and_then(Value::as_str)?.to_string();
        let arguments = match func.get("arguments") {
            Some(Value::String(s)) => {
                serde_json::from_str(s).unwrap_or_else(|_| Value::Object(serde_json::Map::new()))
            }
            Some(other) => other.clone(),
            None => Value::Object(serde_json::Map::new()),
        };
        return Some(ToolCall {
            id,
            name,
            arguments,
        });
    }

    let name = call.get("name").and_then(Value::as_str)?.to_string();
    let arguments = call
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| Value::Object(serde_json::Map::new()));
    Some(ToolCall {
        id,
        name,
        arguments,
    })
}

#[derive(Deserialize)]
struct NonStreamingEnvelope {
    result: Value,
}

fn strip_think_blocks(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(start) = rest.find("<think>") {
        out.push_str(&rest[..start]);
        let after_start = &rest[start + "<think>".len()..];
        if let Some(end) = after_start.find("</think>") {
            rest = &after_start[end + "</think>".len()..];
        } else {
            rest = "";
            break;
        }
    }
    out.push_str(rest);
    out.trim_start().to_string()
}

fn parse_non_streaming_json<F: FnMut(&str)>(
    body: &str,
    on_delta: &mut F,
) -> Result<GatewayStreamOutcome, AssistantError> {
    let env: NonStreamingEnvelope = serde_json::from_str(body)
        .map_err(|err| AssistantError::Gateway(format!("invalid AI JSON response: {err}")))?;
    let mut outcome = GatewayStreamOutcome::default();
    let mut partials = Vec::new();
    if let Some(choices) = env.result.get("choices").and_then(Value::as_array) {
        for choice in choices {
            if let Some(msg) = choice.get("message") {
                if let Some(calls) = msg.get("tool_calls").and_then(Value::as_array) {
                    for (idx, call) in calls.iter().enumerate() {
                        if let Some(parsed) = parse_direct_tool_call(call, idx) {
                            outcome.tool_calls.push(parsed);
                        }
                    }
                }
                if let Some(text) = msg.get("content").and_then(Value::as_str) {
                    let cleaned = strip_think_blocks(text);
                    // Suppress intermediate "I'll do X" narration when structured tool calls
                    // are present so the user sees clean tool execution followed by one
                    // grounded final confirmation after tools complete.
                    if !cleaned.is_empty() && outcome.tool_calls.is_empty() {
                        outcome.text.push_str(&cleaned);
                        on_delta(&cleaned);
                    }
                }
            }
        }
    } else {
        apply_sse_chunk(&env.result, &mut outcome, &mut partials, on_delta);
    }
    finalize_partial_tools(partials, &mut outcome.tool_calls);
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_openai_streaming_deltas_and_tool_calls() {
        let mut outcome = GatewayStreamOutcome::default();
        let mut partials = Vec::new();
        let mut streamed = String::new();

        let chunk1: Value = serde_json::json!({
            "choices": [{ "delta": { "content": "Hello " } }]
        });
        let chunk2: Value = serde_json::json!({
            "choices": [{
                "delta": {
                    "tool_calls": [{
                        "index": 0,
                        "id": "call_1",
                        "function": { "name": "set_timeframe", "arguments": "{\"interval\":" }
                    }]
                }
            }]
        });
        let chunk3: Value = serde_json::json!({
            "choices": [{
                "delta": {
                    "tool_calls": [{
                        "index": 0,
                        "function": { "arguments": "\"15m\"}" }
                    }]
                }
            }]
        });

        apply_sse_chunk(&chunk1, &mut outcome, &mut partials, &mut |d| {
            streamed.push_str(d);
        });
        apply_sse_chunk(&chunk2, &mut outcome, &mut partials, &mut |d| {
            streamed.push_str(d);
        });
        apply_sse_chunk(&chunk3, &mut outcome, &mut partials, &mut |d| {
            streamed.push_str(d);
        });
        finalize_partial_tools(partials, &mut outcome.tool_calls);

        assert_eq!(streamed, "Hello ");
        assert_eq!(outcome.tool_calls.len(), 1);
        assert_eq!(outcome.tool_calls[0].name, "set_timeframe");
        assert_eq!(outcome.tool_calls[0].arguments["interval"], "15m");
    }

    #[test]
    fn dual_format_workers_ai_sse_chunk_never_duplicates_tokens() {
        let mut outcome = GatewayStreamOutcome::default();
        let mut partials = Vec::new();
        let mut streamed = String::new();
        let dual_chunk: Value = serde_json::json!({
            "response": "Hello",
            "choices": [{ "delta": { "content": "Hello" } }]
        });
        apply_sse_chunk(&dual_chunk, &mut outcome, &mut partials, &mut |d| {
            streamed.push_str(d);
        });
        assert_eq!(streamed, "Hello");
        assert_eq!(outcome.text, "Hello");
    }

    #[test]
    fn non_streaming_strips_think_tags_and_suppresses_tool_turn_narration() {
        let with_tool = r#"{"result":{"choices":[{"message":{"role":"assistant","content":"<think>planning</think>I'll add it now.","tool_calls":[{"id":"c1","type":"function","function":{"name":"create_custom_study","arguments":"{\"name\":\"EMA\",\"description\":\"3 EMAs\"}"}}]}}]}}"#;
        let mut streamed = String::new();
        let outcome = parse_non_streaming_json(with_tool, &mut |d| streamed.push_str(d)).unwrap();
        assert_eq!(outcome.tool_calls.len(), 1);
        assert_eq!(outcome.text, "");
        assert_eq!(streamed, "");

        let final_turn = r#"{"result":{"choices":[{"message":{"role":"assistant","content":"<think>done</think>Added Triple EMA to your chart."}}]}}"#;
        let outcome2 = parse_non_streaming_json(final_turn, &mut |d| streamed.push_str(d)).unwrap();
        assert_eq!(outcome2.text, "Added Triple EMA to your chart.");
        assert_eq!(streamed, "Added Triple EMA to your chart.");
    }
}
