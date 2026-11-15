//! Shared data types for the harness, plus the two seams the rest of the
//! core implements later:
//!
//! - [`LlmClient`] — model access (core-providers). The required method is
//!   exactly `complete(&self, messages) -> String`; a provided
//!   `complete_with_tools` layers structured tool-call support on top so a
//!   plain text-only provider still drives the ReAct tool loop, while a
//!   provider with native function calling can override it.
//! - [`ToolExecutor`] — tool execution (core-tools).

use std::collections::HashMap;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// Every failure the harness can report. No panics cross a harness boundary:
///
/// - tool failures become error *observations* inside the turn,
/// - turn-level failures (`max_turns`, token budget) become
///   [`TurnResult`] with `success: false`,
/// - transport failures (the model or executor itself blew up) are returned
///   as `Err(AgentError)` so the caller (the wired harness) can record them honestly.
/// What KIND of provider failure an [`LlmError`] is — classified once,
/// at the wiring seam where the structured provider error still
/// exists, so presentation code never string-matches raw provider
/// text again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LlmErrorKind {
    /// HTTP 429 without a quota signal — wait and retry later.
    RateLimited,
    /// The plan/quota window is exhausted; `quota_reset_at` says when.
    QuotaExhausted,
    /// The account is dead at the provider (service disabled, invalid
    /// licence/grant). Retrying will never fix it — the owner must
    /// change provider or sign in with another account.
    AuthDead,
    /// The named model does not exist at this provider.
    ModelNotFound,
    Timeout,
    Network,
    /// The conversation no longer fits the model's context window.
    ContextOverflow,
    Other,
}

/// A provider failure with its structure intact: classification,
/// HTTP status, provider retry guidance, and the earliest known
/// quota reset. `raw` is the provider's own message and is what
/// `Display` shows, so log lines and `AgentError` text are unchanged
/// from the old string-flattened world.
#[derive(Debug, Clone)]
pub struct LlmError {
    pub kind: LlmErrorKind,
    pub status: Option<u16>,
    pub retry_after: Option<std::time::Duration>,
    /// Unix seconds of the earliest known quota reset, when any
    /// plan-usage signal names one.
    pub quota_reset_at: Option<i64>,
    pub provider: Option<String>,
    pub raw: String,
}

impl LlmError {
    /// An unclassified error from raw text (scripted test clients,
    /// synthetic failures).
    pub fn other(raw: impl Into<String>) -> Self {
        Self {
            kind: LlmErrorKind::Other,
            status: None,
            retry_after: None,
            quota_reset_at: None,
            provider: None,
            raw: raw.into(),
        }
    }
}

impl std::fmt::Display for LlmError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.raw)
    }
}

impl From<String> for LlmError {
    fn from(raw: String) -> Self {
        Self::other(raw)
    }
}

impl From<&str> for LlmError {
    fn from(raw: &str) -> Self {
        Self::other(raw)
    }
}

#[derive(Debug, Error)]
pub enum AgentError {
    /// The model call itself failed (network, auth, provider error).
    #[error("LLM call failed: {0}")]
    Llm(LlmError),
    /// The tool executor itself failed (not a tool-level error observation).
    #[error("tool execution failed: {0}")]
    Tool(String),
    /// A plan / graph was structurally unusable (cycle, unknown dependency,
    /// unparseable planner output).
    #[error("invalid plan: {0}")]
    InvalidPlan(String),
    /// Filesystem or other I/O failure (trajectory export, ...).
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

// ---------------------------------------------------------------------------
// Messages
// ---------------------------------------------------------------------------

/// One chat message in the live context.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    /// `"system"`, `"user"`, `"assistant"` or `"tool"`.
    pub role: String,
    pub content: String,
    /// Set on assistant messages that request tool calls.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub tool_calls: Option<Vec<ToolCall>>,
    /// Set on tool messages: the id of the call being answered.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub tool_call_id: Option<String>,
    /// Images attached to this message (vision input), if any.
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub images: Vec<MessageImage>,
    /// For the leading system message only: byte offset in `content`
    /// where the prompt's byte-stable region ends (see
    /// `compose_system_prompt` in the server and the ToolDeck seating
    /// in the ReAct loop). The wiring adapter lifts it into
    /// `providers::ChatRequest::system_cache_boundary` so the
    /// Anthropic client can split its cache breakpoints there.
    /// Never serialized — it is a property of this turn's assembly,
    /// not of the conversation.
    #[serde(skip)]
    pub cache_boundary: Option<usize>,
}

/// One image attached to a message: raw base64 (no data: prefix).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MessageImage {
    pub mime: String,
    pub data_base64: String,
}

impl Message {
    pub fn system(content: impl Into<String>) -> Self {
        Self { role: "system".into(), content: content.into(), tool_calls: None, tool_call_id: None, images: Vec::new(), cache_boundary: None }
    }
    pub fn user(content: impl Into<String>) -> Self {
        Self { role: "user".into(), content: content.into(), tool_calls: None, tool_call_id: None, images: Vec::new(), cache_boundary: None }
    }
    pub fn assistant(content: impl Into<String>) -> Self {
        Self { role: "assistant".into(), content: content.into(), tool_calls: None, tool_call_id: None, images: Vec::new(), cache_boundary: None }
    }
    pub fn tool(tool_call_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            role: "tool".into(),
            content: content.into(),
            tool_calls: None,
            tool_call_id: Some(tool_call_id.into()),
            images: Vec::new(),
            cache_boundary: None,
        }
    }
}

// ---------------------------------------------------------------------------
// Tools
// ---------------------------------------------------------------------------

/// A single tool invocation requested by the model.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    /// JSON object of arguments (Python: `Dict[str, Any]`).
    pub arguments: Value,
    /// Gemini 3 `thoughtSignature` belonging to this call; must be
    /// echoed back in history or Google rejects the next request.
    pub thought_signature: Option<String>,
}

/// The observation produced by executing a [`ToolCall`].
#[derive(Debug, Clone)]
pub struct ToolResult {
    pub tool_call_id: String,
    pub name: String,
    /// Observation text fed back to the model.
    pub output: String,
    /// True when the observation is an error (unknown tool, refusal,
    /// malformed arguments, tool raised).
    pub is_error: bool,
}

/// A tool call as parsed out of one assistant turn.
///
/// `args_error` is `Some` when the model emitted malformed JSON arguments:
/// such a call never reaches a tool; the loop turns it into an error
/// observation telling the model to retry with valid JSON (mirrors the
/// Python `args_error` path).
#[derive(Debug, Clone)]
pub struct ParsedToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
    pub args_error: Option<String>,
    /// Gemini 3 `thoughtSignature` for this call (see providers::ToolCall).
    pub thought_signature: Option<String>,
}

/// A tool's schema as handed to the model.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolSchema {
    pub name: String,
    pub description: String,
    /// JSON-Schema-ish parameter spec (opaque to the harness).
    pub parameters: Value,
}

// ---------------------------------------------------------------------------
// Model responses
// ---------------------------------------------------------------------------

/// Token usage reported by one model call. Cache counters mirror
/// `providers::Usage` — they ride through the harness so the turn's
/// usage record can persist them (cache hit-rate measurability);
/// they are details of the provider's own accounting, never added
/// into input/output.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    #[serde(default)]
    pub cache_read_tokens: u64,
    #[serde(default)]
    pub cache_write_tokens: u64,
}

/// Structured model response: the Python `LLMResponse` shape
/// (`content`, `thought`, `tool_calls`, `usage`, `finish_reason`).
#[derive(Debug, Clone)]
pub struct LlmResponse {
    pub content: String,
    /// The model's private reasoning, if the provider separates it
    /// (Python strips `<thought>...</thought>` blocks into this).
    pub thought: Option<String>,
    pub tool_calls: Vec<ParsedToolCall>,
    pub usage: Option<Usage>,
    pub finish_reason: String,
}

// ---------------------------------------------------------------------------
// Turn results
// ---------------------------------------------------------------------------

/// One think → act → observe step of a turn.
#[derive(Debug, Clone)]
pub struct ReactStep {
    pub thought: String,
    pub action: Option<ToolCall>,
    pub observation: Option<String>,
}

/// Outcome of one [`crate::harness::react::ReActLoop::run_turn`].
#[derive(Debug, Clone)]
pub struct TurnResult {
    pub success: bool,
    pub final_answer: String,
    pub steps: Vec<ReactStep>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// `"ok"`, `"max_turns"`, `"budget_exhausted"`, `"cancelled"` or
    /// `"early_exit:<reason>"`.
    pub stop_reason: String,
    /// `Some` when the turn stopped without a final answer.
    pub error: Option<String>,
}

/// One observable step of a turn, forwarded to the UI as an SSE `status`
/// event so the "Thoughts" timeline shows real progress.
///
/// Never faked: a phase is emitted only when the corresponding step
/// actually runs in the turn. A turn with no tool calls emits no
/// `tool_call`/`tool_result` phases; a web-search tool emits `searching`
/// instead of the generic `tool_call`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnPhase {
    /// Phase key: `thinking`, `reasoning`, `tool_call`, `searching`,
    /// `tool_result`, `writing`, `done`.
    pub phase: String,
    /// Extra detail, e.g. the tool name for `tool_call`/`tool_result`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl TurnPhase {
    pub fn new(phase: &str) -> Self {
        Self {
            phase: phase.to_string(),
            detail: None,
        }
    }

    pub fn with_detail(phase: &str, detail: &str) -> Self {
        Self {
            phase: phase.to_string(),
            detail: Some(detail.to_string()),
        }
    }
}

// ---------------------------------------------------------------------------
// Seams
// ---------------------------------------------------------------------------

/// Model access. Implemented later by core-providers.
///
/// The one required method returns raw text, exactly as specified. The
/// provided `complete_with_tools` method is what the ReAct loop actually
/// calls: its default implementation renders the tool catalog into the
/// prompt and parses tool calls back out of fenced ` ```toolcall ` JSON
/// blocks, so even a text-only provider can drive the tool loop. A
/// provider with native function calling should override it and return
/// [`LlmResponse`] built from the native tool-call payload.
#[async_trait]
pub trait LlmClient: Send + Sync {
    /// The model this client is bound to, when it has a single fixed
    /// model. Used for cost accounting (e.g. Council budgets price
    /// worker turns at standard list prices). Default: unknown —
    /// callers must treat the cost as unknown rather than guess.
    fn model_id(&self) -> Option<String> {
        None
    }

    /// Raw text completion over the message history.
    async fn complete(&self, messages: &[Message]) -> Result<String, AgentError>;

    /// Streaming variant of [`LlmClient::complete_with_tools`]: text
    /// tokens are forwarded live to `token_tx` (as `TurnPhase` "token"
    /// events) while the full structured response is assembled.
    /// Default: no streaming — just the plain call, so scripted/test
    /// clients keep working unchanged.
    async fn stream_with_tools(
        &self,
        messages: &[Message],
        tools: &[ToolSchema],
        _token_tx: Option<&tokio::sync::mpsc::UnboundedSender<TurnPhase>>,
    ) -> Result<LlmResponse, AgentError> {
        self.complete_with_tools(messages, tools).await
    }

    /// Structured completion with tool-call support.
    ///
    /// Default: text round-trip through [`parse_toolcall_fences`].
    /// Override for native function calling.
    async fn complete_with_tools(
        &self,
        messages: &[Message],
        tools: &[ToolSchema],
    ) -> Result<LlmResponse, AgentError> {
        let mut outgoing: Vec<Message> = messages.to_vec();
        if !tools.is_empty() {
            outgoing.push(Message::system(render_tool_catalog(tools)));
        }
        let text = self.complete(&outgoing).await?;
        let (content, tool_calls) = parse_toolcall_fences(&text);
        Ok(LlmResponse {
            finish_reason: if tool_calls.is_empty() { "stop" } else { "tool_calls" }.to_string(),
            content,
            thought: None,
            tool_calls,
            usage: None,
        })
    }
}

/// Tool execution. Implemented later by core-tools.
#[async_trait]
pub trait ToolExecutor: Send + Sync {
    /// Execute one validated tool call and return its observation.
    /// A tool-level failure should be returned as an `Ok(ToolResult)` with
    /// `is_error: true`; `Err` is reserved for the executor itself breaking.
    async fn execute(&self, call: &ToolCall) -> Result<ToolResult, AgentError>;
}

// ---------------------------------------------------------------------------
// Text tool-call protocol (default `complete_with_tools` implementation)
// ---------------------------------------------------------------------------

/// Render the tool catalog as prompt text for text-only providers.
///
/// Each tool becomes one line `name: description`, followed by a short
/// protocol description. Kept compact: the [`crate::harness::react`]
/// `ToolSelector` already prunes this list before it reaches the model.
fn render_tool_catalog(tools: &[ToolSchema]) -> String {
    let mut out = String::from(
        "You have access to these tools. To call one or more tools, emit one fenced block per call:\n\
         ```toolcall\n{\"name\": \"tool_name\", \"arguments\": {\"arg\": \"value\"}}\n```\n\
         Anything outside toolcall fences is treated as your reply text.\n\nTOOLS:\n",
    );
    for t in tools {
        out.push_str(&format!("- {}: {}\n", t.name, t.description));
    }
    out
}

/// Split raw model text into reply content + parsed tool calls.
///
/// Tool calls are written as Markdown-style fenced blocks whose info string
/// is `toolcall` and whose body is a single JSON object with a string field
/// `name` and an object field `arguments`. Unparseable payloads (or a
/// missing `name`) become [`ParsedToolCall`]s with `args_error` set — the
/// loop turns those into "retry with valid JSON" observations instead of
/// calling a tool.
pub fn parse_toolcall_fences(text: &str) -> (String, Vec<ParsedToolCall>) {
    let mut calls: Vec<ParsedToolCall> = Vec::new();
    let mut content = String::new();
    let mut rest = text;
    let mut n = 0usize;

    while let Some(start) = rest.find("```toolcall") {
        content.push_str(&rest[..start]);
        let after_open = &rest[start + "```toolcall".len()..];
        let (payload, tail) = match after_open.find("```") {
            Some(end) => (&after_open[..end], &after_open[end + 3..]),
            None => (after_open, ""),
        };
        n += 1;
        let payload = payload.trim();
        match serde_json::from_str::<Value>(payload) {
            Ok(Value::Object(map)) => {
                let name = map.get("name").and_then(Value::as_str).unwrap_or("").to_string();
                let arguments = map.get("arguments").cloned().unwrap_or(Value::Null);
                if name.is_empty() || !arguments.is_object() {
                    calls.push(ParsedToolCall {
                        id: format!("call_{n}"),
                        name,
                        arguments: Value::Object(Default::default()),
                        args_error: Some(format!("malformed toolcall payload: {payload}")),
                        thought_signature: None,
                    });
                } else {
                    calls.push(ParsedToolCall { id: format!("call_{n}"), name, arguments, args_error: None, thought_signature: None });
                }
            }
            _ => calls.push(ParsedToolCall {
                id: format!("call_{n}"),
                name: String::new(),
                arguments: Value::Object(Default::default()),
                args_error: Some(format!("malformed toolcall payload: {payload}")),
                thought_signature: None,
            }),
        }
        rest = tail;
    }
    content.push_str(rest);
    (content.trim().to_string(), calls)
}

/// Convenience: name → schema index over a schema slice (first wins).
pub fn schema_index(schemas: &[ToolSchema]) -> HashMap<&str, &ToolSchema> {
    let mut index = HashMap::new();
    for s in schemas {
        index.entry(s.name.as_str()).or_insert(s);
    }
    index
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parse_fences_extracts_calls_and_keeps_prose() {
        let text = "Let me read that file.\n```toolcall\n{\"name\": \"read_file\", \"arguments\": {\"path\": \"a.rs\"}}\n```\nDone.";
        let (content, calls) = parse_toolcall_fences(text);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "read_file");
        assert_eq!(calls[0].arguments, json!({"path": "a.rs"}));
        assert!(calls[0].args_error.is_none());
        assert!(content.contains("Let me read that file."));
        assert!(content.contains("Done."));
        assert!(!content.contains("toolcall"));
    }

    #[test]
    fn parse_fences_marks_malformed_payload() {
        let text = "```toolcall\n{\"name\": \"read_file\", \"arguments\": {oops}\n```";
        let (_, calls) = parse_toolcall_fences(text);
        assert_eq!(calls.len(), 1);
        assert!(calls[0].args_error.is_some());
    }

    #[test]
    fn parse_fences_empty_text_yields_no_calls() {
        let (content, calls) = parse_toolcall_fences("Just a plain answer.");
        assert!(calls.is_empty());
        assert_eq!(content, "Just a plain answer.");
    }

    #[test]
    fn render_catalog_lists_every_tool() {
        let schemas = vec![
            ToolSchema { name: "a".into(), description: "does a".into(), parameters: json!({}) },
            ToolSchema { name: "b".into(), description: "does b".into(), parameters: json!({}) },
        ];
        let catalog = render_tool_catalog(&schemas);
        assert!(catalog.contains("- a: does a"));
        assert!(catalog.contains("- b: does b"));
        assert!(catalog.contains("```toolcall"));
    }
}
