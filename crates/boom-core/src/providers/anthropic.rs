//! Anthropic provider client.
//!
//! `POST {base_url}/v1/messages` with the `x-api-key` header and
//! `anthropic-version: 2023-06-01`. There is no Anthropic client in the Python
//! codebase (only OpenAI-compatible), so the message conversion here follows
//! the Messages API contract:
//!
//! - [`Role::System`] messages become the top-level `system` parameter.
//! - [`Role::Tool`] messages become `user` turns with `tool_result` blocks,
//!   correlated via [`Message::tool_call_id`].
//! - Assistant [`Message::tool_calls`] become `tool_use` content blocks, so a
//!   returned [`ChatResponse`] can be fed back as history for multi-turn tool
//!   use.
//!
//! Streaming uses Anthropic's named SSE events (`message_start`,
//! `content_block_delta`, `message_delta`, ...); `input_json_delta` chunks are
//! accumulated per content-block index and emitted once as `tool_calls`.

use super::{
    drive_stream, effective_model, ensure_success, get_u64, none_if_blank, trunc,
    ChatRequest, ChatResponse, EventQueue, EventStream, LlmClient, Message, ProviderError,
    Role, SseEvent, StreamAccumulator, StreamEvent, ToolCall, Usage,
};
use async_trait::async_trait;
use serde_json::Value;
use std::{collections::BTreeMap, time::Duration};

/// Version header required by the Anthropic API.
const ANTHROPIC_VERSION: &str = "2023-06-01";

/// Fallback when the request does not set `max_tokens` (the API requires it).
const DEFAULT_MAX_TOKENS: u32 = 4096;

pub struct AnthropicClient {
    base_url: String,
    api_key: Option<String>,
    model: String,
    http: reqwest::Client,
}

impl AnthropicClient {
    pub fn new(
        base_url: impl Into<String>,
        api_key: Option<String>,
        model: impl Into<String>,
        timeout: Duration,
    ) -> Result<Self, ProviderError> {
        let http = reqwest::Client::builder()
            .timeout(timeout)
            .build()
            .map_err(ProviderError::from_reqwest)?;
        Ok(Self {
            base_url: base_url.into().trim_end_matches('/').to_string(),
            api_key: api_key.filter(|k| !k.trim().is_empty()),
            model: model.into(),
            http,
        })
    }

    fn key(&self) -> Result<&str, ProviderError> {
        self.api_key.as_deref().ok_or_else(|| {
            ProviderError::MissingKey(
                "No API key configured for Anthropic. Provide api_key in ProviderConfig."
                    .to_string(),
            )
        })
    }

    fn text_block(text: &str) -> Value {
        serde_json::json!({"type": "text", "text": text})
    }

    /// Append a message, merging with the previous one when the role matches
    /// (the API requires strict user/assistant alternation).
    fn push_message(out: &mut Vec<Value>, role: &str, blocks: Vec<Value>) {
        let blocks: Vec<Value> = blocks
            .into_iter()
            .filter(|b| {
                // The API rejects empty text blocks.
                !(b.get("type").and_then(|t| t.as_str()) == Some("text")
                    && b
                        .get("text")
                        .and_then(|t| t.as_str())
                        .map(str::is_empty)
                        .unwrap_or(true))
            })
            .collect();
        if blocks.is_empty() {
            return;
        }
        if let Some(last) = out.last_mut() {
            if last.get("role").and_then(|r| r.as_str()) == Some(role) {
                if let Some(content) = last.get_mut("content").and_then(|c| c.as_array_mut()) {
                    content.extend(blocks);
                    return;
                }
            }
        }
        out.push(serde_json::json!({"role": role, "content": blocks}));
    }

    /// Convert [`Message`]s to `(system, messages)` for the Messages API.
    /// `pub(crate)` so tests can assert on the exact wire format.
    pub(crate) fn convert_messages(messages: &[Message]) -> (Option<String>, Vec<Value>) {
        let mut system_parts: Vec<String> = Vec::new();
        let mut out: Vec<Value> = Vec::new();
        for m in messages {
            match m.role {
                Role::System => system_parts.push(m.content.clone()),
                Role::User => {
                    let mut blocks = vec![Self::text_block(&m.content)];
                    // Vision input: native image blocks.
                    for img in &m.images {
                        blocks.push(serde_json::json!({
                            "type": "image",
                            "source": {
                                "type": "base64",
                                "media_type": img.mime,
                                "data": img.data_base64,
                            },
                        }));
                    }
                    Self::push_message(&mut out, "user", blocks);
                }
                Role::Assistant => {
                    let mut blocks = Vec::new();
                    if !m.content.is_empty() {
                        blocks.push(Self::text_block(&m.content));
                    }
                    for tc in &m.tool_calls {
                        blocks.push(serde_json::json!({
                            "type": "tool_use",
                            "id": tc.id,
                            "name": tc.name,
                            "input": tc.arguments,
                        }));
                    }
                    Self::push_message(&mut out, "assistant", blocks);
                }
                Role::Tool => {
                    // tool_call_id carries the tool_use id from the assistant turn.
                    let block = serde_json::json!({
                        "type": "tool_result",
                        "tool_use_id": m.tool_call_id.clone().unwrap_or_default(),
                        "content": m.content,
                    });
                    Self::push_message(&mut out, "user", vec![block]);
                }
            }
        }
        let system = if system_parts.is_empty() {
            None
        } else {
            Some(system_parts.join("\n\n"))
        };
        (system, out)
    }

    /// Whether prompt caching may be requested for this client.
    ///
    /// Boom never sent `cache_control` before, so Anthropic's prompt
    /// cache — the only caching the Messages API has — could never
    /// engage, even though the usage parser has always read the
    /// cache counters back. Breakpoints are only emitted for the
    /// official endpoint: a custom `base_url` may front an
    /// Anthropic-compatible gateway that rejects unknown block
    /// fields, and those keep today's exact wire shape.
    fn prompt_caching(&self) -> bool {
        let host = self
            .base_url
            .split("://")
            .nth(1)
            .unwrap_or(&self.base_url)
            .split('/')
            .next()
            .unwrap_or("");
        host == "api.anthropic.com"
    }

    /// Build the `/v1/messages` JSON body. `pub(crate)` for unit tests.
    pub(crate) fn build_body(&self, req: &ChatRequest, model: &str, stream: bool) -> Value {
        let (system, messages) = Self::convert_messages(&req.messages);
        let caching = self.prompt_caching();
        let cache_control = serde_json::json!({"type": "ephemeral"});
        // Long-TTL variant for the byte-stable breakpoints (tools,
        // stable system head): Boom's stable prefix is re-read on
        // every step of every turn of a bot, but owner turns arrive
        // in bursts separated by >5-minute silences, where the
        // default ephemeral entry has expired and the full prefix is
        // re-billed as a fresh 1.25x write. The 1h entry costs 2x
        // once and then reads at 0.1x for the whole hour — it wins
        // whenever the prefix would be re-written at least twice in
        // an hour under the 5m TTL (two bursts), and its worst case
        // is bounded at +0.75x of the prefix per idle hour. Anthropic
        // requires longer TTLs to precede shorter ones in prefix
        // order, so the 1h breakpoints sit on tools + system and the
        // 5m one stays on the conversation tail (steps of a turn are
        // seconds apart; 5m is ample there).
        let cache_control_1h = serde_json::json!({"type": "ephemeral", "ttl": "1h"});
        // Per-provider effort → native `thinking.budget_tokens`. The API
        // requires max_tokens > budget_tokens, so the cap is raised when
        // thinking is enabled.
        let max_tokens = match req.effort {
            Some(effort) => req
                .max_tokens
                .unwrap_or(DEFAULT_MAX_TOKENS)
                .max(effort.anthropic_budget() + 1024),
            None => req.max_tokens.unwrap_or(DEFAULT_MAX_TOKENS),
        };
        let mut body = serde_json::json!({
            "model": model,
            "max_tokens": max_tokens,
            "messages": messages,
            "stream": stream,
        });
        if let Some(effort) = req.effort {
            body["thinking"] = serde_json::json!({
                "type": "enabled",
                "budget_tokens": effort.anthropic_budget(),
            });
        }
        if let Some(system) = system {
            if caching {
                // Array form. When the caller marked the system
                // prompt's cache boundary (the end of its
                // byte-stable region — see
                // `ChatRequest::system_cache_boundary`), the system
                // is split into TWO text blocks at that offset: the
                // stable head carries the breakpoint (1h TTL), the
                // volatile tail (memory, goal, lessons, the clock
                // line) carries none. Before this split the whole
                // system was one block, so ANY tail churn — the
                // clock rolling over every minute, a memory save, a
                // goal step — invalidated the system breakpoint AND
                // the conversation-tail breakpoint behind it, and
                // cross-turn caching on this route was effectively
                // limited to the tools-only prefix. The two blocks
                // concatenate to the exact original bytes (the split
                // lands on the "\n\n" section separator, which stays
                // at the head of the tail block), so the model sees
                // the identical prompt.
                //
                // Without a valid boundary the historical one-block
                // shape is kept (default 5m TTL): the caller could
                // not prove which part is stable.
                let boundary = req.system_cache_boundary.filter(|&b| {
                    b > 0 && b < system.len() && system.is_char_boundary(b)
                });
                match boundary {
                    Some(b) => {
                        body["system"] = serde_json::json!([
                            {
                                "type": "text",
                                "text": &system[..b],
                                "cache_control": cache_control_1h,
                            },
                            {
                                "type": "text",
                                "text": &system[b..],
                            },
                        ]);
                    }
                    None => {
                        body["system"] = serde_json::json!([{
                            "type": "text",
                            "text": system,
                            "cache_control": cache_control,
                        }]);
                    }
                }
            } else {
                body["system"] = Value::String(system);
            }
        }
        if let Some(temperature) = req.temperature {
            body["temperature"] = serde_json::json!(temperature);
        }
        if let Some(tools) = req.tools.as_deref().filter(|t| !t.is_empty()) {
            let mut mapped: Vec<Value> = tools
                .iter()
                .map(|t| {
                    serde_json::json!({
                        "name": t.name,
                        "description": t.description.clone().unwrap_or_default(),
                        "input_schema": t.parameters,
                    })
                })
                .collect();
            if caching {
                // A breakpoint on the LAST tool caches the whole
                // tool-definition block (it leads the prefix). The
                // tool list is byte-stable for a given bot + deck
                // state, so it gets the same 1h TTL as the stable
                // system head (and must precede the 5m tail
                // breakpoint in prefix order anyway).
                if let Some(last) = mapped.last_mut() {
                    last["cache_control"] = cache_control_1h.clone();
                }
            }
            body["tools"] = Value::Array(mapped);
        }
        if caching {
            // Conversation-tail breakpoint: marks the end of the
            // conversation so far. The next request of the turn
            // (the conversation only grows) prefix-matches up to
            // the previous tail via Anthropic's breakpoint
            // look-back, so accumulated history is read from cache
            // instead of reprocessed. Together with the system and
            // tool breakpoints this uses 3 of the allowed 4.
            if let Some(last_msg) = body["messages"].as_array_mut().and_then(|m| m.last_mut()) {
                if let Some(blocks) = last_msg
                    .get_mut("content")
                    .and_then(|c| c.as_array_mut())
                {
                    if let Some(last_block) = blocks.last_mut() {
                        last_block["cache_control"] = cache_control.clone();
                    }
                }
            }
        }
        body
    }

    /// Parse a non-streaming message body. `pub(crate)` for unit tests.
    pub(crate) fn parse_response(data: &Value) -> Result<ChatResponse, ProviderError> {
        if data.get("type").and_then(|v| v.as_str()) == Some("error") {
            let msg = data
                .get("error")
                .and_then(|e| e.get("message"))
                .and_then(|v| v.as_str())
                .unwrap_or("unknown error");
            return Err(ProviderError::Api {
                retry_after: None,
                status: 200,
                message: format!("Anthropic error: {}", trunc(msg, 400)),
            });
        }
        let mut content = String::new();
        let mut thought = String::new();
        let mut tool_calls = Vec::new();
        if let Some(blocks) = data.get("content").and_then(|v| v.as_array()) {
            for block in blocks {
                match block.get("type").and_then(|v| v.as_str()) {
                    Some("text") => {
                        if let Some(t) = block.get("text").and_then(|v| v.as_str()) {
                            content.push_str(t);
                        }
                    }
                    Some("thinking") => {
                        // Extended-thinking blocks map onto `thought`, like
                        // `<thought>` tags in the OpenAI client.
                        if let Some(t) = block.get("thinking").and_then(|v| v.as_str()) {
                            thought.push_str(t);
                        }
                    }
                    Some("tool_use") => tool_calls.push(ToolCall {
                        id: block
                            .get("id")
                            .and_then(|v| v.as_str())
                            .map(str::to_string)
                            .unwrap_or_else(|| format!("call_{}", tool_calls.len())),
                        name: block
                            .get("name")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string(),
                        arguments: block
                            .get("input")
                            .cloned()
                            .unwrap_or_else(|| Value::Object(Default::default())),
                        args_error: None,
                        thought_signature: None,
                    }),
                    _ => {}
                }
            }
        }
        let usage = data.get("usage").map(|u| Usage {
            input_tokens: get_u64(u, "input_tokens"),
            output_tokens: get_u64(u, "output_tokens"),
            cache_read_tokens: get_u64(u, "cache_read_input_tokens"),
            cache_write_tokens: get_u64(u, "cache_creation_input_tokens"),
            reasoning_tokens: 0,
        });
        Ok(ChatResponse {
            content,
            thought: none_if_blank(thought),
            tool_calls,
            usage,
            finish_reason: data
                .get("stop_reason")
                .and_then(|v| v.as_str())
                .map(str::to_string),
        })
    }
}

// The API key must never leak through Debug / logging.
impl std::fmt::Debug for AnthropicClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AnthropicClient")
            .field("base_url", &self.base_url)
            .field("api_key", &self.api_key.as_ref().map(|_| "[redacted]"))
            .field("model", &self.model)
            .finish_non_exhaustive()
    }
}

#[async_trait]
impl LlmClient for AnthropicClient {
    async fn complete(&self, req: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        let model = effective_model(&self.model, req);
        let url = format!("{}/v1/messages", self.base_url);
        let resp = self
            .http
            .post(&url)
            .header("x-api-key", self.key()?)
            .header("anthropic-version", ANTHROPIC_VERSION)
            .json(&self.build_body(req, model, false))
            .send()
            .await
            .map_err(ProviderError::from_reqwest)?;
        let resp = ensure_success(resp, "anthropic", model).await?;
        let data: Value = resp.json().await.map_err(ProviderError::json_error)?;
        Self::parse_response(&data)
    }

    async fn stream(&self, req: &ChatRequest) -> Result<EventStream, ProviderError> {
        let model = effective_model(&self.model, req);
        let url = format!("{}/v1/messages", self.base_url);
        let resp = self
            .http
            .post(&url)
            .header("x-api-key", self.key()?)
            .header("anthropic-version", ANTHROPIC_VERSION)
            .header("Accept", "text/event-stream")
            .json(&self.build_body(req, model, true))
            .send()
            .await
            .map_err(ProviderError::from_reqwest)?;
        let resp = ensure_success(resp, "anthropic", model).await?;
        Ok(drive_stream(resp, AnthropicStreamAccum::new()))
    }

    fn provider_id(&self) -> &'static str {
        "anthropic"
    }

    fn default_model(&self) -> &str {
        &self.model
    }
}

/// A `tool_use` block being assembled from `input_json_delta` chunks.
#[derive(Debug, Default)]
struct PendingToolUse {
    id: Option<String>,
    name: String,
    json: String,
}

/// Streaming accumulator for Anthropic's named SSE events.
#[derive(Debug, Default)]
pub(crate) struct AnthropicStreamAccum {
    queue: EventQueue,
    tools: BTreeMap<u32, PendingToolUse>,
    usage: Usage,
}

impl AnthropicStreamAccum {
    pub fn new() -> Self {
        Self::default()
    }
}

impl StreamAccumulator for AnthropicStreamAccum {
    fn feed(&mut self, event: &SseEvent) {
        if self.queue.is_done() || self.queue.has_failed() {
            return;
        }
        let data = event.data.trim();
        if data.is_empty() {
            return;
        }
        let v: Value = match serde_json::from_str(data) {
            Ok(v) => v,
            Err(_) => return, // malformed frames are not fatal
        };
        match event.event.as_str() {
            "message_start" => {
                if let Some(u) = v.get("message").and_then(|m| m.get("usage")) {
                    self.usage.input_tokens = get_u64(u, "input_tokens");
                }
            }
            "content_block_start" => {
                let index = v.get("index").and_then(|i| i.as_u64()).unwrap_or(0) as u32;
                if let Some(block) = v.get("content_block") {
                    if block.get("type").and_then(|t| t.as_str()) == Some("tool_use") {
                        self.tools.insert(
                            index,
                            PendingToolUse {
                                id: block
                                    .get("id")
                                    .and_then(|i| i.as_str())
                                    .map(str::to_string),
                                name: block
                                    .get("name")
                                    .and_then(|n| n.as_str())
                                    .unwrap_or("")
                                    .to_string(),
                                json: String::new(),
                            },
                        );
                    }
                }
            }
            "content_block_delta" => {
                let index = v.get("index").and_then(|i| i.as_u64()).unwrap_or(0) as u32;
                if let Some(delta) = v.get("delta") {
                    match delta.get("type").and_then(|t| t.as_str()) {
                        Some("text_delta") => {
                            if let Some(t) = delta.get("text").and_then(|t| t.as_str()) {
                                if !t.is_empty() {
                                    self.queue.push_event(StreamEvent::Token {
                                        text: t.to_string(),
                                    });
                                }
                            }
                        }
                        Some("thinking_delta") => {
                            if let Some(t) = delta.get("thinking").and_then(|t| t.as_str()) {
                                if !t.is_empty() {
                                    self.queue.push_event(StreamEvent::Reasoning {
                                        text: t.to_string(),
                                    });
                                }
                            }
                        }
                        Some("input_json_delta") => {
                            if let Some(p) = delta.get("partial_json").and_then(|p| p.as_str()) {
                                self.tools.entry(index).or_default().json.push_str(p);
                            }
                        }
                        _ => {}
                    }
                }
            }
            "message_delta" => {
                if let Some(u) = v.get("usage") {
                    let out = get_u64(u, "output_tokens");
                    if out > 0 {
                        self.usage.output_tokens = out;
                    }
                }
            }
            "error" => {
                let msg = v
                    .get("error")
                    .and_then(|e| e.get("message"))
                    .and_then(|m| m.as_str())
                    .unwrap_or("unknown stream error");
                self.queue.push_error(ProviderError::StreamError(format!(
                    "Anthropic stream error: {}",
                    trunc(msg, 400)
                )));
            }
            _ => {} // ping, message_stop, content_block_stop carry nothing
        }
    }

    fn finish(&mut self) {
        if self.queue.is_done() || self.queue.has_failed() {
            return;
        }
        // BTreeMap iteration is sorted by content-block index.
        let mut calls = Vec::new();
        for (index, slot) in std::mem::take(&mut self.tools) {
            let raw = if slot.json.is_empty() {
                None
            } else {
                Some(Value::String(slot.json))
            };
            let (arguments, args_error) =
                super::openai::parse_tool_arguments(raw.as_ref());
            calls.push(ToolCall {
                id: slot.id.unwrap_or_else(|| format!("call_{index}")),
                name: slot.name,
                arguments,
                args_error,
                thought_signature: None,
            });
        }
        if !calls.is_empty() {
            self.queue.push_event(StreamEvent::ToolCalls { calls });
        }
        let usage = std::mem::take(&mut self.usage);
        let has_usage = usage.input_tokens > 0 || usage.output_tokens > 0;
        self.queue.push_event(StreamEvent::Done {
            usage: has_usage.then_some(usage),
            thought: None,
        });
        self.queue.set_finished();
    }

    fn pop(&mut self) -> Option<Result<String, ProviderError>> {
        self.queue.pop()
    }

    fn is_done(&self) -> bool {
        self.queue.is_done()
    }

    fn push_transport_error(&mut self, e: ProviderError) {
        self.queue.push_error(e);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn build_body_maps_effort_to_thinking_budget() {
        let client = AnthropicClient::new(
            "https://api.anthropic.com",
            Some("k".to_string()),
            "claude-x",
            std::time::Duration::from_secs(30),
        )
        .unwrap();
        let mut req = ChatRequest::new("claude-x", vec![]);
        let body = client.build_body(&req, "claude-x", false);
        assert!(body.get("thinking").is_none());
        req.effort = Some(crate::providers::EffortLevel::Medium);
        let body = client.build_body(&req, "claude-x", false);
        assert_eq!(body["thinking"]["type"], serde_json::json!("enabled"));
        assert_eq!(body["thinking"]["budget_tokens"], serde_json::json!(8192));
        // max_tokens must exceed the thinking budget.
        assert!(body["max_tokens"].as_u64().unwrap() > 8192);
    }

    use super::*;

    fn client() -> AnthropicClient {
        AnthropicClient::new(
            "https://api.anthropic.com",
            Some("sk-ant-test".to_string()),
            "claude-sonnet-4-5",
            Duration::from_secs(120),
        )
        .unwrap()
    }

    #[test]
    fn build_body_converts_messages() {
        let c = client();
        let req = ChatRequest::new(
            "claude-sonnet-4-5",
            vec![
                Message::system("Be concise."),
                Message::system("Second line."),
                Message::user("Weather?"),
                Message::tool_result("toolu_1", "{\"temp\": 22}"),
            ],
        );
        let body = c.build_body(&req, "claude-sonnet-4-5", false);
        assert_eq!(body["model"], serde_json::json!("claude-sonnet-4-5"));
        assert_eq!(body["max_tokens"], serde_json::json!(4096));
        assert_eq!(body["stream"], serde_json::json!(false));
        // Official endpoint: the system prompt goes out in array
        // form carrying a prompt-cache breakpoint; the text itself
        // is the same joined string as before.
        assert_eq!(
            body["system"],
            serde_json::json!([{
                "type": "text",
                "text": "Be concise.\n\nSecond line.",
                "cache_control": {"type": "ephemeral"},
            }])
        );
        // user + tool_result merge into one user turn (alternation).
        assert_eq!(body["messages"].as_array().unwrap().len(), 1);
        let msg = &body["messages"][0];
        assert_eq!(msg["role"], serde_json::json!("user"));
        assert_eq!(msg["content"][0]["type"], serde_json::json!("text"));
        assert_eq!(
            msg["content"][1]["type"],
            serde_json::json!("tool_result")
        );
        assert_eq!(
            msg["content"][1]["tool_use_id"],
            serde_json::json!("toolu_1")
        );
    }

    #[test]
    fn build_body_maps_tools_to_input_schema() {
        let c = client();
        let mut req = ChatRequest::new("m", vec![Message::user("hi")]);
        req.tools = Some(vec![crate::providers::ToolSpec {
            name: "get_weather".to_string(),
            description: Some("Get weather".to_string()),
            parameters: serde_json::json!({"type": "object"}),
        }]);
        let body = c.build_body(&req, "m", false);
        assert_eq!(
            body["tools"][0]["input_schema"],
            serde_json::json!({"type": "object"})
        );
        assert_eq!(body["tools"][0]["name"], serde_json::json!("get_weather"));
    }

    /// Count `cache_control` breakpoints anywhere in a request body.
    fn count_breakpoints(v: &Value) -> usize {
        match v {
            Value::Object(m) => {
                m.iter()
                    .map(|(k, val)| {
                        (if k == "cache_control" { 1 } else { 0 }) + count_breakpoints(val)
                    })
                    .sum()
            }
            Value::Array(a) => a.iter().map(count_breakpoints).sum(),
            _ => 0,
        }
    }

    #[test]
    fn build_body_places_three_cache_breakpoints_for_official_endpoint() {
        let c = client();
        let mut assistant = Message::assistant("");
        assistant.tool_calls = vec![crate::providers::ToolCall {
            id: "toolu_1".to_string(),
            name: "get_weather".to_string(),
            arguments: serde_json::json!({"city": "Hanoi"}),
            args_error: None,
            thought_signature: None,
        }];
        let mut req = ChatRequest::new(
            "claude-sonnet-4-5",
            vec![
                Message::system("Be concise."),
                Message::user("Weather?"),
                assistant,
                Message::tool_result("toolu_1", "{\"temp\": 22}"),
            ],
        );
        req.tools = Some(vec![
            crate::providers::ToolSpec {
                name: "get_weather".to_string(),
                description: Some("Get weather".to_string()),
                parameters: serde_json::json!({"type": "object"}),
            },
            crate::providers::ToolSpec {
                name: "get_time".to_string(),
                description: Some("Get time".to_string()),
                parameters: serde_json::json!({"type": "object"}),
            },
        ]);
        let body = c.build_body(&req, "claude-sonnet-4-5", false);
        // System block breakpoint.
        assert_eq!(
            body["system"][0]["cache_control"],
            serde_json::json!({"type": "ephemeral"})
        );
        // Only the LAST tool carries the tools breakpoint — with the
        // 1h TTL (byte-stable prefix; see build_body).
        assert!(body["tools"][0].get("cache_control").is_none());
        assert_eq!(
            body["tools"][1]["cache_control"],
            serde_json::json!({"type": "ephemeral", "ttl": "1h"})
        );
        // Conversation tail: the last block of the last message (the
        // tool_result) carries the third breakpoint.
        let msgs = body["messages"].as_array().unwrap();
        let last = msgs.last().unwrap();
        let blocks = last["content"].as_array().unwrap();
        assert_eq!(
            blocks.last().unwrap()["cache_control"],
            serde_json::json!({"type": "ephemeral"})
        );
        // Never more than Anthropic's 4-breakpoint limit.
        assert_eq!(count_breakpoints(&body), 3);
    }

    #[test]
    fn build_body_splits_system_at_the_cache_boundary() {
        let c = client();
        // A composed-style system: stable head, "\n\n", volatile tail.
        let stable = "BOT PROMPT\n\nSHARED POLICY\n\nTOOL INDEX";
        let tail = "\n\nMemory: user likes tea\n\nCURRENT LOCAL DATE AND TIME: Monday";
        let system = format!("{stable}{tail}");
        let mut req = ChatRequest::new(
            "claude-sonnet-4-5",
            vec![Message::system(system.clone()), Message::user("hi")],
        );
        req.system_cache_boundary = Some(stable.len());
        let body = c.build_body(&req, "claude-sonnet-4-5", false);
        let blocks = body["system"].as_array().unwrap();
        assert_eq!(blocks.len(), 2);
        // The stable head carries the 1h breakpoint; the volatile
        // tail carries none.
        assert_eq!(blocks[0]["text"], serde_json::json!(stable));
        assert_eq!(
            blocks[0]["cache_control"],
            serde_json::json!({"type": "ephemeral", "ttl": "1h"})
        );
        assert_eq!(blocks[1]["text"], serde_json::json!(tail));
        assert!(blocks[1].get("cache_control").is_none());
        // The two blocks concatenate to the exact original system
        // bytes — the model sees the identical prompt.
        let joined = format!(
            "{}{}",
            blocks[0]["text"].as_str().unwrap(),
            blocks[1]["text"].as_str().unwrap()
        );
        assert_eq!(joined, system);
        // Breakpoints: stable system + conversation tail (no tools
        // in this request) = 2, within the 4 limit.
        assert_eq!(count_breakpoints(&body), 2);
    }

    #[test]
    fn build_body_ignores_an_invalid_cache_boundary() {
        let c = client();
        let system = "Be concise. Always.";
        for bad in [Some(0), Some(system.len()), Some(system.len() + 5), Some(3)] {
            // 0 = empty head; len = empty tail; len+5 = out of
            // range; 3 is a char boundary here but splits mid-word —
            // still a valid split mechanically, so use a multibyte
            // case below for the real char-boundary check.
            let mut req = ChatRequest::new(
                "claude-sonnet-4-5",
                vec![Message::system(system), Message::user("hi")],
            );
            req.system_cache_boundary = bad;
            let body = c.build_body(&req, "claude-sonnet-4-5", false);
            let blocks = body["system"].as_array().unwrap();
            if bad == Some(3) {
                assert_eq!(blocks.len(), 2, "offset 3 is a legal split");
            } else {
                assert_eq!(blocks.len(), 1, "boundary {bad:?} must not split");
                assert_eq!(blocks[0]["text"], serde_json::json!(system));
            }
        }
        // A boundary inside a multibyte char is not a char boundary
        // and must fall back to the one-block shape.
        let system = "Bot: đèn\n\nClock: now";
        let mut req = ChatRequest::new(
            "claude-sonnet-4-5",
            vec![Message::system(system), Message::user("hi")],
        );
        req.system_cache_boundary = Some(6); // inside 'đ' (bytes 5..7)
        let body = c.build_body(&req, "claude-sonnet-4-5", false);
        let blocks = body["system"].as_array().unwrap();
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0]["text"], serde_json::json!(system));
    }

    #[test]
    fn build_body_keeps_legacy_shape_for_custom_base_url() {
        let c = AnthropicClient::new(
            "https://gateway.example.com/anthropic",
            Some("sk-test".to_string()),
            "claude-sonnet-4-5",
            Duration::from_secs(120),
        )
        .unwrap();
        let mut req = ChatRequest::new(
            "claude-sonnet-4-5",
            vec![Message::system("Be concise."), Message::user("hi")],
        );
        req.tools = Some(vec![crate::providers::ToolSpec {
            name: "get_weather".to_string(),
            description: Some("Get weather".to_string()),
            parameters: serde_json::json!({"type": "object"}),
        }]);
        let body = c.build_body(&req, "claude-sonnet-4-5", false);
        // String system, zero breakpoints anywhere — byte-for-byte
        // the pre-caching wire shape for non-official endpoints.
        assert_eq!(body["system"], serde_json::json!("Be concise."));
        assert_eq!(count_breakpoints(&body), 0);
    }

    #[test]
    fn parse_response_reads_blocks() {
        let data = serde_json::json!({
            "id": "msg_01",
            "type": "message",
            "role": "assistant",
            "content": [
                {"type": "thinking", "thinking": "user wants weather"},
                {"type": "text", "text": "I'll check."},
                {"type": "tool_use", "id": "toolu_01", "name": "get_weather",
                 "input": {"city": "Hanoi"}}
            ],
            "stop_reason": "tool_use",
            "usage": {"input_tokens": 25, "output_tokens": 40,
                      "cache_read_input_tokens": 10, "cache_creation_input_tokens": 5}
        });
        let resp = AnthropicClient::parse_response(&data).unwrap();
        assert_eq!(resp.content, "I'll check.");
        assert_eq!(resp.thought.as_deref(), Some("user wants weather"));
        assert_eq!(resp.tool_calls.len(), 1);
        assert_eq!(resp.tool_calls[0].id, "toolu_01");
        assert_eq!(
            resp.tool_calls[0].arguments,
            serde_json::json!({"city": "Hanoi"})
        );
        let u = resp.usage.unwrap();
        assert_eq!(u.input_tokens, 25);
        assert_eq!(u.output_tokens, 40);
        assert_eq!(u.cache_read_tokens, 10);
        assert_eq!(u.cache_write_tokens, 5);
        assert_eq!(resp.finish_reason.as_deref(), Some("tool_use"));
    }

    #[test]
    fn parse_response_error_type_is_api_error() {
        let data = serde_json::json!({
            "type": "error",
            "error": {"type": "authentication_error", "message": "invalid key"}
        });
        assert!(matches!(
            AnthropicClient::parse_response(&data),
            Err(ProviderError::Api { .. })
        ));
    }

    fn feed_all(accum: &mut AnthropicStreamAccum, events: &[(&str, &str)]) -> Vec<String> {
        for (name, data) in events {
            accum.feed(&SseEvent {
                event: name.to_string(),
                data: data.to_string(),
            });
        }
        accum.finish();
        let mut out = Vec::new();
        while let Some(item) = accum.pop() {
            out.push(item.unwrap());
        }
        out
    }

    #[test]
    fn sse_accum_reassembles_tool_use() {
        let mut accum = AnthropicStreamAccum::new();
        let out = feed_all(
            &mut accum,
            &[
                ("message_start", r#"{"type":"message_start","message":{"usage":{"input_tokens":25,"output_tokens":0}}}"#),
                ("content_block_delta", r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"I'll check "}}"#),
                ("content_block_delta", r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"the weather."}}"#),
                ("content_block_start", r#"{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_01","name":"get_weather","input":{}}}"#),
                ("content_block_delta", r#"{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"city\":"}}"#),
                ("content_block_delta", r#"{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":" \"Hanoi\"}"}}"#),
                ("message_delta", r#"{"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":40}}"#),
                ("message_stop", r#"{"type":"message_stop"}"#),
                ("ping", r#"{"type":"ping"}"#),
            ],
        );
        // 2 tokens + tool_calls + done
        assert_eq!(out.len(), 4);
        assert_eq!(
            StreamEvent::from_json(&out[0]).unwrap(),
            StreamEvent::Token { text: "I'll check ".to_string() }
        );
        assert_eq!(
            StreamEvent::from_json(&out[1]).unwrap(),
            StreamEvent::Token { text: "the weather.".to_string() }
        );
        match StreamEvent::from_json(&out[2]).unwrap() {
            StreamEvent::ToolCalls { calls } => {
                assert_eq!(calls.len(), 1);
                assert_eq!(calls[0].id, "toolu_01");
                assert_eq!(calls[0].name, "get_weather");
                assert_eq!(calls[0].arguments, serde_json::json!({"city": "Hanoi"}));
                assert_eq!(calls[0].args_error, None);
            }
            other => panic!("expected ToolCalls, got {other:?}"),
        }
        match StreamEvent::from_json(&out[3]).unwrap() {
            StreamEvent::Done { usage, .. } => {
                let u = usage.unwrap();
                assert_eq!(u.input_tokens, 25);
                assert_eq!(u.output_tokens, 40);
            }
            other => panic!("expected Done, got {other:?}"),
        }
    }

    #[test]
    fn client_debug_redacts_key() {
        let dbg = format!("{:?}", client());
        assert!(dbg.contains("[redacted]"));
        assert!(!dbg.contains("sk-ant-test"));
    }

    #[tokio::test]
    async fn missing_key_fails_before_network() {
        let c = AnthropicClient::new(
            "https://api.anthropic.com",
            None,
            "claude-sonnet-4-5",
            Duration::from_secs(5),
        )
        .unwrap();
        let req = ChatRequest::new("m", vec![Message::user("hi")]);
        assert!(matches!(
            c.complete(&req).await,
            Err(ProviderError::MissingKey(_))
        ));
        assert!(matches!(
            c.stream(&req).await,
            Err(ProviderError::MissingKey(_))
        ));
    }
}
