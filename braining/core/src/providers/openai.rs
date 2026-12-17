//! OpenAI and OpenAI-compatible provider client.
//!
//! Covers the `openai`, `xai`, `deepseek`, `ollama`, and `custom` provider
//! ids: `POST {base_url}/chat/completions` with a Bearer token, exactly like
//! `LLMProvider` in `agent/src/providers/llm.py` (thought scrubbing,
//! reasoning-content fallback, tool-call argument error capture, SSE tool-call
//! delta accumulation, `stream_options.include_usage`).
//!
//! This client is the ONE canonical OpenAI-compatible wire implementation:
//! every gateway that speaks the dialect (hosted APIs, local servers,
//! self-hosted routers configured as `custom`) goes through the same
//! base-URL normalization ([`normalize_base_url`]), request builder,
//! response/SSE parsers, and error-envelope handling. Per-endpoint
//! differences are declared as data in [`CompatCaps`] — never as ad-hoc
//! provider-name checks scattered through the request path.

use super::{
    drive_stream, effective_model, ensure_success, format_error_envelope, none_if_blank, trunc,
    ChatRequest, ChatResponse, EventQueue, EventStream, LlmClient, ProviderError, ProviderKind,
    SseEvent, StreamAccumulator, StreamEvent, ToolCall, Usage,
};
use async_trait::async_trait;
use serde_json::Value;
use std::{collections::BTreeMap, time::Duration};

/// Normalize an OpenAI-compatible base URL into the canonical form every
/// Dias caller builds on: `{base}/chat/completions` and `{base}/models`
/// must both resolve by simple concatenation.
///
/// Rules (applied in order):
/// - surrounding whitespace and trailing `/`s are stripped;
/// - a pasted full endpoint ending in `/chat/completions` loses that
///   suffix (the client appends it itself);
/// - a bare **official** host (`api.openai.com`, `api.x.ai`,
///   `api.deepseek.com`) gains `/v1`: those roots serve no
///   OpenAI-compatible API at all, so a path-less base there is
///   unambiguously the versioned root pasted without its suffix.
///   Every other base is used verbatim — local and `custom` endpoints
///   may legitimately serve the dialect at the root, and Dias has
///   always treated a stored base_url as authoritative.
///
/// Shared by the chat client, model discovery, and the settings probe
/// so all three resolve the same configured base the same way.
fn extract_host(url: &str) -> String {
    url.split("://")
        .nth(1)
        .unwrap_or(url)
        .split('/')
        .next()
        .unwrap_or("")
        .split(':')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
}

pub(crate) fn normalize_base_url(raw: &str) -> String {
    let mut base = raw.trim().trim_end_matches('/').to_string();
    if let Some(stripped) = base.strip_suffix("/chat/completions") {
        base = stripped.trim_end_matches('/').to_string();
    }
    let host = extract_host(&base);
    let has_path = base
        .split("://")
        .nth(1)
        .map(|rest| rest.contains('/'))
        .unwrap_or(false);
    if !has_path
        && matches!(
            host.as_str(),
            "api.openai.com" | "api.x.ai" | "api.deepseek.com"
        )
    {
        base.push_str("/v1");
    }
    base
}

/// Whether the base URL points at OpenAI's own API surface (official
/// endpoint or an Azure OpenAI resource).
fn is_openai_host(base_url: &str) -> bool {
    let host = extract_host(base_url);
    host == "api.openai.com" || host.ends_with(".openai.azure.com")
}

/// Whether a model id belongs to OpenAI's reasoning families, whose API
/// surface differs from the chat models: they require
/// `max_completion_tokens` (rejecting `max_tokens`) and are the models
/// `reasoning_effort` applies to. Gateway-prefixed ids
/// (`vendor/model`) are matched on their final segment.
fn is_reasoning_model_family(model: &str) -> bool {
    let m = model.rsplit('/').next().unwrap_or(model);
    ["o1", "o3", "o4", "gpt-5"].iter().any(|p| {
        m == *p
            || m.starts_with(&format!("{p}-"))
            || m.starts_with(&format!("{p}."))
    })
}

/// Declared capability profile for one OpenAI-compatible endpoint —
/// the single place per-endpoint dialect differences live, so the
/// request builder never branches on provider names inline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CompatCaps {
    /// Send `max_completion_tokens` instead of `max_tokens`
    /// (OpenAI reasoning families reject `max_tokens` outright).
    pub max_completion_tokens: bool,
    /// The endpoint accepts `reasoning_effort`. OpenAI's API rejects
    /// it for non-reasoning models, and DeepSeek/Ollama do not
    /// document it, so it is only sent where it is known to belong:
    /// OpenAI reasoning models, xAI, and `custom` gateways (which are
    /// configured precisely to pass OpenAI fields through).
    pub reasoning_effort: bool,
    /// The endpoint accepts `prompt_cache_key`. OpenAI's prompt cache
    /// routes on a hash of the prompt's first ~256 tokens; a
    /// caller-supplied key is combined with that hash to colocate
    /// requests sharing a long prefix. Only emitted to OpenAI's own
    /// hosts — arbitrary compatible backends may reject unknown fields.
    pub prompt_cache_key: bool,
}

/// Resolve the capability profile for a (kind, base_url, model) triple.
pub(crate) fn compat_caps(kind: ProviderKind, base_url: &str, model: &str) -> CompatCaps {
    let openai_host = is_openai_host(base_url);
    let reasoning_model = is_reasoning_model_family(model);
    CompatCaps {
        max_completion_tokens: (kind == ProviderKind::OpenAI || openai_host) && reasoning_model,
        reasoning_effort: match kind {
            ProviderKind::OpenAI => reasoning_model,
            ProviderKind::Custom if openai_host => reasoning_model,
            ProviderKind::Xai | ProviderKind::Custom => true,
            _ => false,
        },
        prompt_cache_key: openai_host,
    }
}

/// OpenAI / OpenAI-compatible chat client.
///
/// `kind` selects the registry entry (`openai`, `xai`, `deepseek`, `ollama`,
/// `custom`); `needs_key` comes from it — keyless providers like Ollama send
/// no `Authorization` header.
pub struct OpenAiClient {
    base_url: String,
    api_key: Option<String>,
    model: String,
    kind: ProviderKind,
    http: reqwest::Client,
}

impl OpenAiClient {
    pub fn new(
        base_url: impl Into<String>,
        api_key: Option<String>,
        model: impl Into<String>,
        timeout: Duration,
        kind: ProviderKind,
    ) -> Result<Self, ProviderError> {
        debug_assert!(
            kind.is_openai_compatible(),
            "OpenAiClient only serves OpenAI-compatible providers"
        );
        let http = reqwest::Client::builder()
            .timeout(timeout)
            .build()
            .map_err(ProviderError::from_reqwest)?;
        Ok(Self {
            base_url: normalize_base_url(&base_url.into()),
            api_key: api_key.filter(|k| !k.trim().is_empty()),
            model: model.into(),
            kind,
            http,
        })
    }

    /// The configured key, or [`ProviderError::MissingKey`] when the provider
    /// requires one. Returns `""` for keyless providers (Ollama).
    fn key(&self) -> Result<&str, ProviderError> {
        match self.api_key.as_deref() {
            Some(k) => Ok(k),
            None if self.kind.needs_key() => Err(ProviderError::MissingKey(format!(
                "No API key configured for OpenAI-compatible provider at {}. \
                 Provide api_key in ProviderConfig.",
                self.base_url
            ))),
            None => Ok(""),
        }
    }

    /// The model a request will actually run under (the request's own
    /// model, else this client's default), or a Dias-side error when
    /// both are empty. Failing here — before any HTTP — replaces the
    /// gateway's opaque `400 Missing model` with an actionable message.
    fn model_or_err<'a>(&'a self, req: &'a ChatRequest) -> Result<&'a str, ProviderError> {
        let model = effective_model(&self.model, req);
        if model.trim().is_empty() {
            return Err(ProviderError::Parse(format!(
                "no model configured for provider '{}' at {}: pick a model for this \
                 provider in Settings → Providers before chatting",
                self.kind.id(),
                self.base_url
            )));
        }
        Ok(model)
    }

    /// Build the `/chat/completions` JSON body. `pub(crate)` so tests can
    /// assert on the exact wire format without network I/O.
    pub(crate) fn build_body(&self, req: &ChatRequest, model: &str, stream: bool) -> Value {
        // Messages are rendered into the OpenAI wire shape explicitly:
        // images become content parts (text + image_url data URIs) and
        // assistant tool calls become `{id, type: "function", function:
        // {name, arguments: "<json string>"}}` — Dias's internal
        // `ToolCall` shape is NOT the wire shape, so a raw serde
        // passthrough would send history strict gateways reject.
        let messages: Vec<Value> = req
            .messages
            .iter()
            .map(|m| {
                let mut v = serde_json::to_value(m).unwrap_or(Value::Null);
                if let Some(obj) = v.as_object_mut() {
                    if !m.images.is_empty() {
                        let mut parts = vec![serde_json::json!({
                            "type": "text", "text": m.content,
                        })];
                        for img in &m.images {
                            parts.push(serde_json::json!({
                                "type": "image_url",
                                "image_url": { "url": img.data_url() },
                            }));
                        }
                        obj.insert("content".to_string(), Value::Array(parts));
                        obj.remove("images");
                    }
                    if !m.tool_calls.is_empty() {
                        let wire: Vec<Value> = m
                            .tool_calls
                            .iter()
                            .map(|tc| {
                                let arguments = match &tc.arguments {
                                    Value::String(s) => s.clone(),
                                    other => other.to_string(),
                                };
                                serde_json::json!({
                                    "id": tc.id,
                                    "type": "function",
                                    "function": {
                                        "name": tc.name,
                                        "arguments": arguments,
                                    },
                                })
                            })
                            .collect();
                        obj.insert("tool_calls".to_string(), Value::Array(wire));
                    }
                }
                v
            })
            .collect();
        let caps = compat_caps(self.kind, &self.base_url, model);
        let mut body = serde_json::json!({
            "model": model,
            "messages": messages,
            "stream": stream,
        });
        if stream {
            // Ask for the final usage block; without it streamed turns report 0 tokens.
            body["stream_options"] = serde_json::json!({"include_usage": true});
        }
        if caps.prompt_cache_key {
            if let Some(key) = &req.cache_key {
                body["prompt_cache_key"] = serde_json::json!(key);
            }
        }
        if let Some(max_tokens) = req.max_tokens {
            // OpenAI's reasoning families reject `max_tokens` outright;
            // the declared capability picks the field they accept.
            if caps.max_completion_tokens {
                body["max_completion_tokens"] = Value::from(max_tokens);
            } else {
                body["max_tokens"] = Value::from(max_tokens);
            }
        }
        if let Some(temperature) = req.temperature {
            body["temperature"] = serde_json::json!(temperature);
        }
        // Per-provider effort → native `reasoning_effort`, but only
        // where the declared capability says the endpoint accepts it
        // (OpenAI rejects it for non-reasoning models; DeepSeek and
        // Ollama do not document the field at all).
        if caps.reasoning_effort {
            if let Some(effort) = req.effort {
                body["reasoning_effort"] = serde_json::json!(effort.as_str());
            }
        }
        if let Some(tools) = req.tools.as_deref().filter(|t| !t.is_empty()) {
            let mapped: Vec<Value> = tools
                .iter()
                .map(|t| {
                    let mut func = serde_json::Map::new();
                    func.insert("name".to_string(), Value::String(t.name.clone()));
                    if let Some(desc) = &t.description {
                        func.insert("description".to_string(), Value::String(desc.clone()));
                    }
                    func.insert("parameters".to_string(), t.parameters.clone());
                    serde_json::json!({"type": "function", "function": Value::Object(func)})
                })
                .collect();
            body["tools"] = Value::Array(mapped);
        }
        body
    }

    /// Parse a non-streaming completion body. `pub(crate)` for unit tests.
    pub(crate) fn parse_response(data: &Value, model: &str) -> Result<ChatResponse, ProviderError> {
        if data.get("error").is_some_and(|v| !v.is_null()) {
            // The gateway answered 200 with an error envelope: surface
            // its parsed message/type/code, not a raw JSON dump.
            let detail = super::parse_error_envelope(data)
                .map(|env| format_error_envelope(&env))
                .unwrap_or_else(|| trunc(&data["error"].to_string(), 400));
            return Err(ProviderError::Api {
                retry_after: None,
                status: 200,
                message: format!("LLM error from provider for model '{model}': {detail}"),
            });
        }
        let choice = data
            .get("choices")
            .and_then(|c| c.as_array())
            .and_then(|c| c.first())
            .ok_or_else(|| {
                ProviderError::Parse(format!("LLM returned no choices for model '{model}'"))
            })?;
        let msg = choice.get("message").cloned().unwrap_or(Value::Null);

        let raw_content = msg.get("content").and_then(|c| c.as_str()).unwrap_or("");
        let (inline_thought, content) = super::types::scrub_thought(raw_content);
        // Reasoning models expose chain-of-thought on a dedicated field.
        let mut thought = inline_thought;
        if thought.is_none() {
            if let Some(rc) = msg.get("reasoning_content").and_then(|v| v.as_str()) {
                thought = none_if_blank(rc.trim().to_string());
            }
        }

        let mut tool_calls = Vec::new();
        if let Some(tcs) = msg.get("tool_calls").and_then(|v| v.as_array()) {
            for (i, tc) in tcs.iter().enumerate() {
                let func = tc.get("function").cloned().unwrap_or(Value::Null);
                let (arguments, args_error) = parse_tool_arguments(func.get("arguments"));
                tool_calls.push(ToolCall {
                    id: tc
                        .get("id")
                        .and_then(|v| v.as_str())
                        .map(str::to_string)
                        .unwrap_or_else(|| format!("call_{i}")),
                    name: func
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string(),
                    arguments,
                    args_error,
                    thought_signature: None,
                });
            }
        }

        Ok(ChatResponse {
            content,
            thought,
            tool_calls,
            usage: data.get("usage").map(Self::parse_usage),
            finish_reason: choice
                .get("finish_reason")
                .and_then(|v| v.as_str())
                .map(str::to_string),
        })
    }

    /// Map an OpenAI-style `usage` object onto [`Usage`]. Absent fields stay 0.
    /// Mirrors `LLMProvider.parse_usage` in `llm.py`.
    pub(crate) fn parse_usage(u: &Value) -> Usage {
        let prompt_details = u.get("prompt_tokens_details");
        let completion_details = u.get("completion_tokens_details");
        Usage {
            input_tokens: super::get_u64(u, "prompt_tokens"),
            output_tokens: super::get_u64(u, "completion_tokens"),
            cache_read_tokens: prompt_details.map(|d| super::get_u64(d, "cached_tokens")).unwrap_or(0),
            cache_write_tokens: prompt_details
                .map(|d| super::get_u64(d, "cache_creation_tokens"))
                .unwrap_or(0),
            reasoning_tokens: completion_details
                .map(|d| super::get_u64(d, "reasoning_tokens"))
                .unwrap_or(0),
        }
    }
}

/// Parse accumulated tool-call arguments, mirroring the Python helper:
/// returns `({}, None)` for missing/empty input and captures JSON errors
/// instead of raising.
pub(crate) fn parse_tool_arguments(raw: Option<&Value>) -> (Value, Option<String>) {
    match raw {
        None => (Value::Object(Default::default()), None),
        Some(Value::String(s)) if s.trim().is_empty() => (Value::Object(Default::default()), None),
        Some(Value::String(s)) => match serde_json::from_str(s) {
            Ok(v) => (v, None),
            Err(e) => (
                Value::Object(Default::default()),
                Some(format!("{e}: {}", trunc(s, 200))),
            ),
        },
        Some(v) => (v.clone(), None),
    }
}

// The API key must never leak through Debug / logging.
impl std::fmt::Debug for OpenAiClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenAiClient")
            .field("base_url", &self.base_url)
            .field("api_key", &self.api_key.as_ref().map(|_| "[redacted]"))
            .field("model", &self.model)
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

#[async_trait]
impl LlmClient for OpenAiClient {
    async fn complete(&self, req: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        let model = self.model_or_err(req)?;
        let key = self.key()?;
        let url = format!("{}/chat/completions", self.base_url);

        let mut rb = self.http.post(&url).json(&self.build_body(req, model, false));
        if !key.is_empty() {
            rb = rb.bearer_auth(key);
        }
        let resp = rb.send().await.map_err(ProviderError::from_reqwest)?;
        let resp = ensure_success(resp, "openai-compatible", model).await?;
        let data: Value = resp.json().await.map_err(ProviderError::json_error)?;
        Self::parse_response(&data, model)
    }

    async fn stream(&self, req: &ChatRequest) -> Result<EventStream, ProviderError> {
        let model = self.model_or_err(req)?;
        let key = self.key()?;
        let url = format!("{}/chat/completions", self.base_url);

        let mut rb = self
            .http
            .post(&url)
            .header("Accept", "text/event-stream")
            .json(&self.build_body(req, model, true));
        if !key.is_empty() {
            rb = rb.bearer_auth(key);
        }
        let resp = rb.send().await.map_err(ProviderError::from_reqwest)?;
        let resp = ensure_success(resp, "openai-compatible", model).await?;
        Ok(drive_stream(resp, OpenAiStreamAccum::new()))
    }

    fn provider_id(&self) -> &'static str {
        self.kind.id()
    }

    fn default_model(&self) -> &str {
        &self.model
    }
}

/// One tool call being assembled from `tool_calls` deltas keyed by `index`.
#[derive(Debug, Default)]
struct PendingCall {
    id: Option<String>,
    name: String,
    arguments: String,
}

/// Streaming accumulator for the OpenAI chat-completions SSE dialect.
///
/// Tool calls arrive as deltas keyed by `index` (name/id on the first chunk,
/// JSON `arguments` text split across chunks); they are accumulated here and
/// emitted once as a single `tool_calls` event so consumers never see partial
/// JSON. Mirrors `_iter_sse_events` in `llm.py`.
#[derive(Debug, Default)]
pub(crate) struct OpenAiStreamAccum {
    queue: EventQueue,
    calls: BTreeMap<u32, PendingCall>,
    thought: String,
    usage: Option<Usage>,
}

impl OpenAiStreamAccum {
    pub fn new() -> Self {
        Self::default()
    }
}

impl StreamAccumulator for OpenAiStreamAccum {
    fn feed(&mut self, event: &SseEvent) {
        if self.queue.is_done() || self.queue.has_failed() {
            return;
        }
        let data = event.data.trim();
        if data.is_empty() || data == "[DONE]" {
            return;
        }
        let chunk: Value = match serde_json::from_str(data) {
            Ok(v) => v,
            Err(_) => return, // keep-alive / malformed frames are not fatal
        };
        if chunk.get("error").is_some_and(|v| !v.is_null()) {
            let detail = super::parse_error_envelope(&chunk)
                .map(|env| format_error_envelope(&env))
                .unwrap_or_else(|| trunc(&chunk["error"].to_string(), 400));
            self.queue.push_error(ProviderError::StreamError(format!(
                "LLM stream error: {detail}"
            )));
            return;
        }

        let delta = chunk
            .get("choices")
            .and_then(|c| c.as_array())
            .and_then(|c| c.first())
            .and_then(|c| c.get("delta"))
            .cloned()
            .unwrap_or(Value::Null);

        if let Some(text) = delta.get("content").and_then(|v| v.as_str()) {
            if !text.is_empty() {
                self.queue
                    .push_event(StreamEvent::Token { text: text.to_string() });
            }
        }
        if let Some(rc) = delta.get("reasoning_content").and_then(|v| v.as_str()) {
            if !rc.is_empty() {
                self.thought.push_str(rc);
                self.queue.push_event(StreamEvent::Reasoning {
                    text: rc.to_string(),
                });
            }
        }
        if let Some(tcs) = delta.get("tool_calls").and_then(|v| v.as_array()) {
            for tc in tcs {
                let index = tc.get("index").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                let slot = self.calls.entry(index).or_default();
                if let Some(id) = tc.get("id").and_then(|v| v.as_str()) {
                    slot.id = Some(id.to_string());
                }
                if let Some(func) = tc.get("function") {
                    if let Some(name) = func.get("name").and_then(|v| v.as_str()) {
                        if !name.is_empty() {
                            slot.name = name.to_string();
                        }
                    }
                    if let Some(args) = func.get("arguments").and_then(|v| v.as_str()) {
                        slot.arguments.push_str(args);
                    }
                }
            }
        }
        if let Some(u) = chunk.get("usage").filter(|u| u.is_object()) {
            self.usage = Some(OpenAiClient::parse_usage(u));
        }
    }

    fn finish(&mut self) {
        if self.queue.is_done() || self.queue.has_failed() {
            return;
        }
        // BTreeMap iteration is sorted by index, like Python's sorted().
        let mut calls = Vec::new();
        for (index, slot) in std::mem::take(&mut self.calls) {
            let raw = if slot.arguments.is_empty() {
                None
            } else {
                Some(Value::String(slot.arguments))
            };
            let (arguments, args_error) = parse_tool_arguments(raw.as_ref());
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
        self.queue.push_event(StreamEvent::Done {
            usage: self.usage.take(),
            thought: none_if_blank(std::mem::take(&mut self.thought)),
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
    fn build_body_maps_effort_to_reasoning_effort() {
        let client = OpenAiClient::new(
            "https://api.openai.com/v1",
            Some("k".to_string()),
            "gpt-5.5",
            std::time::Duration::from_secs(30),
            crate::providers::ProviderKind::OpenAI,
        )
        .unwrap();
        let mut req = ChatRequest::new("gpt-5.5", vec![]);
        // None → nothing sent (provider default).
        let body = client.build_body(&req, "gpt-5.5", false);
        assert!(body.get("reasoning_effort").is_none());
        // Some → native param (reasoning family accepts the field).
        req.effort = Some(crate::providers::EffortLevel::High);
        let body = client.build_body(&req, "gpt-5.5", false);
        assert_eq!(body["reasoning_effort"], serde_json::json!("high"));
    }

    #[test]
    fn build_body_gates_reasoning_effort_by_capability() {
        let effort_req = |model: &str| {
            let mut req = ChatRequest::new(model, vec![Message::user("hi")]);
            req.effort = Some(crate::providers::EffortLevel::Low);
            req
        };
        let mk = |base: &str, kind: ProviderKind| {
            OpenAiClient::new(
                base,
                Some("k".to_string()),
                "m",
                Duration::from_secs(30),
                kind,
            )
            .unwrap()
        };
        // OpenAI chat models reject reasoning_effort — it must not ride.
        let c = mk("https://api.openai.com/v1", ProviderKind::OpenAI);
        let body = c.build_body(&effort_req("gpt-4o"), "gpt-4o", false);
        assert!(body.get("reasoning_effort").is_none());
        // DeepSeek does not document the field — gated off.
        let c = mk("https://api.deepseek.com/v1", ProviderKind::DeepSeek);
        let body = c.build_body(&effort_req("deepseek-chat"), "deepseek-chat", false);
        assert!(body.get("reasoning_effort").is_none());
        // Ollama likewise.
        let c = mk("http://localhost:11434/v1", ProviderKind::Ollama);
        let body = c.build_body(&effort_req("llama3.3"), "llama3.3", false);
        assert!(body.get("reasoning_effort").is_none());
        // xAI documents it; custom gateways pass OpenAI fields through.
        let c = mk("https://api.x.ai/v1", ProviderKind::Xai);
        let body = c.build_body(&effort_req("grok-4.7"), "grok-4.7", false);
        assert_eq!(body["reasoning_effort"], serde_json::json!("low"));
        let c = mk("http://localhost:20128/v1", ProviderKind::Custom);
        let body = c.build_body(&effort_req("any"), "any", false);
        assert_eq!(body["reasoning_effort"], serde_json::json!("low"));
    }

    #[test]
    fn build_body_picks_token_cap_field_by_capability() {
        let capped_req = |model: &str| {
            let mut req = ChatRequest::new(model, vec![Message::user("hi")]);
            req.max_tokens = Some(300);
            req
        };
        let c = client(); // OpenAI, default model gpt-4o
        // Reasoning family on OpenAI: max_completion_tokens only.
        let body = c.build_body(&capped_req("gpt-5.5"), "gpt-5.5", false);
        assert_eq!(body["max_completion_tokens"], serde_json::json!(300));
        assert!(body.get("max_tokens").is_none());
        // Chat model on OpenAI: classic max_tokens.
        let body = c.build_body(&capped_req("gpt-4o"), "gpt-4o", false);
        assert_eq!(body["max_tokens"], serde_json::json!(300));
        assert!(body.get("max_completion_tokens").is_none());
        // Same model name through a non-OpenAI gateway kind keeps
        // max_tokens — the capability follows the endpoint, not the name.
        let local = OpenAiClient::new(
            "http://localhost:20128/v1",
            Some("k".to_string()),
            "gpt-5.5",
            Duration::from_secs(30),
            ProviderKind::Custom,
        )
        .unwrap();
        let body = local.build_body(&capped_req("gpt-5.5"), "gpt-5.5", false);
        assert_eq!(body["max_tokens"], serde_json::json!(300));
    }

    #[test]
    fn build_body_renders_history_tool_calls_in_openai_shape() {
        let c = client();
        let mut assistant = Message::assistant("");
        assistant.tool_calls = vec![
            ToolCall {
                id: "call_1".to_string(),
                name: "get_weather".to_string(),
                arguments: serde_json::json!({"city": "Hanoi"}),
                args_error: None,
                thought_signature: None,
            },
            ToolCall {
                id: "call_2".to_string(),
                name: "get_time".to_string(),
                arguments: serde_json::json!("{\"tz\":\"ICT\"}"),
                args_error: Some("earlier parse failure".to_string()),
                thought_signature: Some("sig".to_string()),
            },
        ];
        let req = ChatRequest::new(
            "gpt-4o",
            vec![
                Message::user("weather and time?"),
                assistant,
                Message::tool_result("call_1", "{\"temp\":30}"),
                Message::tool_result("call_2", "{\"time\":\"09:00\"}"),
            ],
        );
        let body = c.build_body(&req, "gpt-4o", false);
        let tcs = body["messages"][1]["tool_calls"].as_array().unwrap();
        assert_eq!(tcs.len(), 2);
        // OpenAI wire shape: {id, type: "function", function: {name, arguments: string}}.
        assert_eq!(tcs[0]["id"], serde_json::json!("call_1"));
        assert_eq!(tcs[0]["type"], serde_json::json!("function"));
        assert_eq!(tcs[0]["function"]["name"], serde_json::json!("get_weather"));
        assert_eq!(
            tcs[0]["function"]["arguments"],
            serde_json::json!("{\"city\":\"Hanoi\"}")
        );
        // Object arguments are stringified; string arguments pass through.
        assert_eq!(
            tcs[1]["function"]["arguments"],
            serde_json::json!("{\"tz\":\"ICT\"}")
        );
        // Internal bookkeeping fields never reach the wire.
        assert!(tcs[0].get("name").is_none());
        assert!(tcs[1].get("args_error").is_none());
        assert!(tcs[1].get("thought_signature").is_none());
        // Tool results keep the standard correlation shape.
        assert_eq!(body["messages"][2]["role"], serde_json::json!("tool"));
        assert_eq!(
            body["messages"][2]["tool_call_id"],
            serde_json::json!("call_1")
        );
    }

    #[test]
    fn normalize_base_url_variants() {
        use super::normalize_base_url as norm;
        // Trailing slash + whitespace.
        assert_eq!(
            norm(" https://api.openai.com/v1/ "),
            "https://api.openai.com/v1"
        );
        // Pasted full endpoint loses the suffix.
        assert_eq!(
            norm("https://api.deepseek.com/v1/chat/completions"),
            "https://api.deepseek.com/v1"
        );
        // Bare OFFICIAL hosts gain /v1 (their roots serve no
        // OpenAI-compatible API at all).
        assert_eq!(
            norm("https://api.openai.com"),
            "https://api.openai.com/v1"
        );
        assert_eq!(
            norm("https://api.x.ai"),
            "https://api.x.ai/v1"
        );
        // Any other bare host is used verbatim: a stored base_url is
        // authoritative, and local endpoints may serve at the root
        // (the settings probe's mock-server contract).
        assert_eq!(
            norm("http://localhost:11434"),
            "http://localhost:11434"
        );
        // Custom gateways may serve at the root — untouched.
        assert_eq!(
            norm("http://localhost:20128"),
            "http://localhost:20128"
        );
        // An explicit non-/v1 path on a custom base is respected.
        assert_eq!(
            norm("http://localhost:20128/api"),
            "http://localhost:20128/api"
        );
        // Already-canonical bases pass through unchanged.
        assert_eq!(
            norm("https://api.x.ai/v1"),
            "https://api.x.ai/v1"
        );
    }

    #[tokio::test]
    async fn empty_model_fails_before_network() {
        // No default model on the client and none on the request: the
        // old behaviour sent "model": "" and let the gateway answer
        // 400 Missing model. Dias must fail first, with its own words.
        let c = OpenAiClient::new(
            "http://127.0.0.1:9",
            Some("k".to_string()),
            "",
            Duration::from_secs(2),
            ProviderKind::Custom,
        )
        .unwrap();
        let req = ChatRequest::new("", vec![Message::user("hi")]);
        match c.complete(&req).await {
            Err(ProviderError::Parse(msg)) => assert!(msg.contains("no model configured")),
            other => panic!("expected Parse error, got {other:?}"),
        }
        match c.stream(&req).await {
            Err(ProviderError::Parse(msg)) => assert!(msg.contains("no model configured")),
            Err(e) => panic!("expected Parse error, got {e:?}"),
            Ok(_) => panic!("expected Parse error, got Ok(stream)"),
        }
    }

    use super::*;
    use crate::providers::types::scrub_thought;
    use crate::providers::Message;

    fn client() -> OpenAiClient {
        OpenAiClient::new(
            "https://api.openai.com/v1",
            Some("sk-test".to_string()),
            "gpt-4o",
            Duration::from_secs(120),
            ProviderKind::OpenAI,
        )
        .unwrap()
    }

    fn sample_request() -> ChatRequest {
        let mut req = ChatRequest::new(
            "gpt-4o",
            vec![
                Message::system("You are helpful."),
                Message::user("What is the weather?"),
            ],
        );
        req.tools = Some(vec![crate::providers::ToolSpec {
            name: "get_weather".to_string(),
            description: Some("Get the weather".to_string()),
            parameters: serde_json::json!({"type": "object", "properties": {}}),
        }]);
        req
    }

    #[test]
    fn build_body_matches_python_payload() {
        let c = client();
        let body = c.build_body(&sample_request(), "gpt-4o", false);
        assert_eq!(body["model"], serde_json::json!("gpt-4o"));
        assert_eq!(body["stream"], serde_json::json!(false));
        assert!(body.get("stream_options").is_none());
        assert_eq!(body["messages"][0]["role"], serde_json::json!("system"));
        let tool = &body["tools"][0];
        assert_eq!(tool["type"], serde_json::json!("function"));
        assert_eq!(tool["function"]["name"], serde_json::json!("get_weather"));
    }

    #[test]
    fn build_body_sends_prompt_cache_key_only_to_openai_endpoints() {
        // Official endpoint + key set → the field rides.
        let c = client();
        let mut req = sample_request();
        req.cache_key = Some("dias-bot-123".to_string());
        let body = c.build_body(&req, "gpt-4o", false);
        assert_eq!(
            body["prompt_cache_key"],
            serde_json::json!("dias-bot-123")
        );
        // Official endpoint, no key → nothing sent.
        let body = c.build_body(&sample_request(), "gpt-4o", false);
        assert!(body.get("prompt_cache_key").is_none());
        // A non-OpenAI OpenAI-compatible endpoint (here: a local
        // gateway kind) must NOT see the field even when a key is
        // set — strict backends reject unknown fields.
        let local = OpenAiClient::new(
            "http://localhost:11434/v1",
            None,
            "llama3",
            Duration::from_secs(120),
            ProviderKind::Ollama,
        )
        .unwrap();
        let body = local.build_body(&req, "llama3", false);
        assert!(body.get("prompt_cache_key").is_none());
        // Azure OpenAI hosts accept it too.
        let azure = OpenAiClient::new(
            "https://myres.openai.azure.com/openai/v1",
            Some("k".to_string()),
            "gpt-4o",
            Duration::from_secs(120),
            ProviderKind::Custom,
        )
        .unwrap();
        let body = azure.build_body(&req, "gpt-4o", false);
        assert_eq!(
            body["prompt_cache_key"],
            serde_json::json!("dias-bot-123")
        );
    }

    #[test]
    fn build_body_stream_requests_usage() {
        let c = client();
        let body = c.build_body(&sample_request(), "gpt-4o", true);
        assert_eq!(body["stream"], serde_json::json!(true));
        assert_eq!(
            body["stream_options"]["include_usage"],
            serde_json::json!(true)
        );
    }

    #[test]
    fn build_body_omits_empty_optionals() {
        let c = client();
        let req = ChatRequest::new("m", vec![Message::user("hi")]);
        let body = c.build_body(&req, "m", false);
        assert!(body.get("tools").is_none());
        assert!(body.get("max_tokens").is_none());
        assert!(body.get("temperature").is_none());
    }

    #[test]
    fn parse_response_extracts_everything() {
        let data = serde_json::json!({
            "id": "chatcmpl-1",
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": "<thought>Need weather data</thought>The weather is sunny.",
                    "tool_calls": [{
                        "id": "call_abc", "type": "function",
                        "function": {"name": "get_weather", "arguments": "{\"city\": \"Hanoi\"}"}
                    }]
                },
                "finish_reason": "tool_calls"
            }],
            "usage": {
                "prompt_tokens": 20, "completion_tokens": 35, "total_tokens": 55,
                "prompt_tokens_details": {"cached_tokens": 4},
                "completion_tokens_details": {"reasoning_tokens": 12}
            }
        });
        let resp = OpenAiClient::parse_response(&data, "gpt-4o").unwrap();
        assert_eq!(resp.content, "The weather is sunny.");
        assert_eq!(resp.thought.as_deref(), Some("Need weather data"));
        assert_eq!(resp.tool_calls.len(), 1);
        assert_eq!(resp.tool_calls[0].id, "call_abc");
        assert_eq!(resp.tool_calls[0].name, "get_weather");
        assert_eq!(
            resp.tool_calls[0].arguments,
            serde_json::json!({"city": "Hanoi"})
        );
        assert_eq!(resp.tool_calls[0].args_error, None);
        let usage = resp.usage.unwrap();
        assert_eq!(usage.input_tokens, 20);
        assert_eq!(usage.output_tokens, 35);
        assert_eq!(usage.cache_read_tokens, 4);
        assert_eq!(usage.reasoning_tokens, 12);
        assert_eq!(resp.finish_reason.as_deref(), Some("tool_calls"));
    }

    #[test]
    fn parse_response_reasoning_content_fallback() {
        let data = serde_json::json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "42",
                    "reasoning_content": "  because reasons  "
                },
                "finish_reason": "stop"
            }]
        });
        let resp = OpenAiClient::parse_response(&data, "deepseek-reasoner").unwrap();
        assert_eq!(resp.content, "42");
        assert_eq!(resp.thought.as_deref(), Some("because reasons"));
    }

    #[test]
    fn parse_response_bad_tool_args_captured() {
        let data = serde_json::json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "",
                    "tool_calls": [{
                        "id": "call_1", "type": "function",
                        "function": {"name": "f", "arguments": "{bad json"}
                    }]
                },
                "finish_reason": "tool_calls"
            }]
        });
        let resp = OpenAiClient::parse_response(&data, "m").unwrap();
        assert_eq!(resp.tool_calls[0].arguments, serde_json::json!({}));
        assert!(resp.tool_calls[0].args_error.is_some());
    }

    #[test]
    fn parse_response_no_choices_is_parse_error() {
        let data = serde_json::json!({"choices": []});
        assert!(matches!(
            OpenAiClient::parse_response(&data, "m"),
            Err(ProviderError::Parse(_))
        ));
    }

    #[test]
    fn parse_response_error_object_is_api_error() {
        let data = serde_json::json!({"error": {"message": "bad key", "type": "auth"}});
        match OpenAiClient::parse_response(&data, "m") {
            Err(ProviderError::Api { status, message, .. }) => {
                assert_eq!(status, 200);
                assert!(message.contains("bad key"));
            }
            other => panic!("expected Api error, got {other:?}"),
        }
    }

    #[test]
    fn scrub_thought_unit() {
        let (t, c) = scrub_thought("a <thought>x</thought> b");
        assert_eq!(t.as_deref(), Some("x"));
        assert_eq!(c, "a  b");
    }

    fn feed_all(accum: &mut OpenAiStreamAccum, payloads: &[&str]) -> Vec<String> {
        for p in payloads {
            accum.feed(&SseEvent {
                event: "message".to_string(),
                data: p.to_string(),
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
    fn sse_accum_reassembles_tool_call_deltas() {
        let mut accum = OpenAiStreamAccum::new();
        let out = feed_all(
            &mut accum,
            &[
                r#"{"choices":[{"index":0,"delta":{"role":"assistant","content":"The weather "},"finish_reason":null}]}"#,
                r#"{"choices":[{"index":0,"delta":{"content":"in Hanoi."},"finish_reason":null}]}"#,
                r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_abc","type":"function","function":{"name":"get_weather","arguments":""}}]},"finish_reason":null}]}"#,
                r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"city\":"}}]},"finish_reason":null}]}"#,
                r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":" \"Hanoi\"}"}}]},"finish_reason":null}]}"#,
                r#"{"choices":[],"usage":{"prompt_tokens":20,"completion_tokens":35,"prompt_tokens_details":{"cached_tokens":2}}}"#,
                "[DONE]",
                "not json at all",
                "",
            ],
        );
        assert_eq!(out.len(), 4);
        let t0 = StreamEvent::from_json(&out[0]).unwrap();
        assert_eq!(
            t0,
            StreamEvent::Token {
                text: "The weather ".to_string()
            }
        );
        let t1 = StreamEvent::from_json(&out[1]).unwrap();
        assert_eq!(
            t1,
            StreamEvent::Token {
                text: "in Hanoi.".to_string()
            }
        );
        match StreamEvent::from_json(&out[2]).unwrap() {
            StreamEvent::ToolCalls { calls } => {
                assert_eq!(calls.len(), 1);
                assert_eq!(calls[0].id, "call_abc");
                assert_eq!(calls[0].name, "get_weather");
                assert_eq!(calls[0].arguments, serde_json::json!({"city": "Hanoi"}));
            }
            other => panic!("expected ToolCalls, got {other:?}"),
        }
        match StreamEvent::from_json(&out[3]).unwrap() {
            StreamEvent::Done { usage, thought } => {
                let u = usage.unwrap();
                assert_eq!(u.input_tokens, 20);
                assert_eq!(u.output_tokens, 35);
                assert_eq!(u.cache_read_tokens, 2);
                assert_eq!(thought, None);
            }
            other => panic!("expected Done, got {other:?}"),
        }
    }

    #[test]
    fn sse_accum_collects_reasoning_and_surfaces_error_payload() {
        let mut accum = OpenAiStreamAccum::new();
        accum.feed(&SseEvent {
            event: "message".to_string(),
            data: r#"{"choices":[{"delta":{"reasoning_content":"let me think"}}]}"#.to_string(),
        });
        accum.finish();
        let mut out = Vec::new();
        while let Some(item) = accum.pop() {
            out.push(item.unwrap());
        }
        // The reasoning streams live as its own event, then Done
        // still carries the accumulated thought for non-streaming
        // consumers.
        assert_eq!(out.len(), 2);
        match StreamEvent::from_json(&out[0]).unwrap() {
            StreamEvent::Reasoning { text } => assert_eq!(text, "let me think"),
            other => panic!("expected Reasoning, got {other:?}"),
        }
        match StreamEvent::from_json(&out[1]).unwrap() {
            StreamEvent::Done { thought, .. } => {
                assert_eq!(thought.as_deref(), Some("let me think"))
            }
            other => panic!("expected Done, got {other:?}"),
        }

        let mut bad = OpenAiStreamAccum::new();
        bad.feed(&SseEvent {
            event: "message".to_string(),
            data: r#"{"error":{"message":"overloaded"}}"#.to_string(),
        });
        bad.finish();
        match bad.pop() {
            Some(Err(ProviderError::StreamError(msg))) => assert!(msg.contains("overloaded")),
            other => panic!("expected StreamError, got {other:?}"),
        }
        assert!(bad.is_done());
    }

    #[test]
    fn client_debug_redacts_key() {
        let dbg = format!("{:?}", client());
        assert!(dbg.contains("[redacted]"));
        assert!(!dbg.contains("sk-test"));
    }

    #[tokio::test]
    async fn missing_key_fails_before_network() {
        let c = OpenAiClient::new(
            "https://api.openai.com/v1",
            None,
            "gpt-4o",
            Duration::from_secs(5),
            ProviderKind::OpenAI,
        )
        .unwrap();
        let req = ChatRequest::new("gpt-4o", vec![Message::user("hi")]);
        assert!(matches!(
            c.complete(&req).await,
            Err(ProviderError::MissingKey(_))
        ));
        assert!(matches!(
            c.stream(&req).await,
            Err(ProviderError::MissingKey(_))
        ));
    }

    #[tokio::test]
    async fn keyless_client_builds_requests_without_auth_header() {
        // Ollama-style: no key required; the key check must not fire.
        // We don't assert the header itself (no network); we assert the
        // request path is reached by checking it fails on connection, not key.
        let c = OpenAiClient::new(
            "http://127.0.0.1:9",
            None,
            "llama3.3",
            Duration::from_secs(2),
            ProviderKind::Ollama,
        )
        .unwrap();
        let req = ChatRequest::new("", vec![Message::user("hi")]);
        // Empty req.model falls back to the client default.
        assert_eq!(super::effective_model("llama3.3", &req), "llama3.3");
        // Connection refused -> transport error, NOT MissingKey.
        assert!(matches!(
            c.complete(&req).await,
            Err(ProviderError::Http(_))
        ));
    }

    #[test]
    fn null_error_and_null_usage_do_not_corrupt_valid_responses() {
        let ok = serde_json::json!({
            "error": null,
            "choices": [{ "message": { "role": "assistant", "content": "hi" }, "finish_reason": "stop" }],
            "usage": { "prompt_tokens": 10, "completion_tokens": 5 }
        });
        let resp = OpenAiClient::parse_response(&ok, "gpt-4o").expect("null error is not an error");
        assert_eq!(resp.content, "hi");

        let mut acc = OpenAiStreamAccum::new();
        let events = feed_all(
            &mut acc,
            &[
                r#"{"error":null,"choices":[{"delta":{"content":"ok"}}],"usage":null}"#,
                r#"{"choices":[],"usage":{"prompt_tokens":12,"completion_tokens":4}}"#,
                r#"{"choices":[],"usage":null}"#,
            ],
        );
        assert!(!acc.queue.has_failed());
        let done = events
            .iter()
            .filter_map(|e| serde_json::from_str::<serde_json::Value>(e).ok())
            .find(|v| v["type"] == "done")
            .expect("done event");
        assert_eq!(done["usage"]["input_tokens"], 12);

        // Custom kind pointing at OpenAI host must still gate reasoning_effort off for gpt-4o.
        let caps = compat_caps(ProviderKind::Custom, "https://API.OPENAI.COM:443/v1", "gpt-4o");
        assert!(!caps.reasoning_effort);
        assert!(caps.prompt_cache_key);
    }
}
