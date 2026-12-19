//! Adapter layer: wires the three independently-built subsystems together.
//!
//! The crate's `harness`, `providers`, `tools` and `server` modules were
//! written against *different* seams, so they cannot be plugged into each
//! other directly:
//!
//! | seam | consumer | producer |
//! |---|---|---|
//! | LLM calls | [`harness::types::LlmClient`][harness_llm] (`&[Message] -> String` / native tool calls) | [`providers::LlmClient`][prov_llm] (`ChatRequest -> ChatResponse`) |
//! | tool execution | [`harness::types::ToolExecutor`][exec] (`ToolCall -> ToolResult`) | [`tools::ToolRegistry`][core_reg] (dispatch by name) |
//! | HTTP tools API | [`server::state::ToolRegistry`][srv_reg] (`list_tools` / `run_tool`) | [`tools::ToolRegistry`][core_reg] |
//!
//! This module provides the adapters that close those gaps, plus
//! [`WiredHarness`] — a [`server::state::Harness`] implementation that runs
//! the real [`harness::react::ReActLoop`] over a real provider client and the
//! real tool registry, so the server can replace its no-op harness default
//! ([`server::defaults::NoHarness`]) with a working backend. (The tool
//! registry already ships the real built-in tools by default via
//! [`ServerToolRegistry`]; [`server::defaults::EmptyToolRegistry`] remains
//! as an opt-in no-op for tests that need the honest-empty state.)
//!
//! [harness_llm]: crate::harness::types::LlmClient
//! [prov_llm]: crate::providers::LlmClient
//! [exec]: crate::harness::types::ToolExecutor
//! [core_reg]: crate::tools::ToolRegistry
//! [srv_reg]: crate::server::state::ToolRegistry
//!
//! ## Usage
//!
//! ```no_run
//! use std::sync::Arc;
//! use dias_core::{
//!     providers::{self, ProviderConfig},
//!     server::AppState,
//!     tools::ToolRegistry,
//!     wiring::{ActiveClient, ProviderLlmAdapter, ServerToolRegistry, WiredHarness},
//! };
//!
//! let tools = Arc::new(ToolRegistry::with_builtins());
//! let mut state = AppState::with_defaults();
//! state.tools = Arc::new(ServerToolRegistry::new(tools.clone()));
//! // WiredHarness needs a factory that builds the ACTIVE client per
//! // turn: `providers::from_config` yields the raw LLM client, which
//! // the factory wraps into an `ActiveClient` carrying the provider
//! // id / model / effort the turn runs with. (The server's own
//! // factory does the same, additionally routing the client through
//! // `proxy::wrap`.)
//! state.harness = Arc::new(WiredHarness::new(
//!     Arc::new(|| {
//!         let cfg = ProviderConfig::new("openai", "gpt-4o").with_api_key("sk-...");
//!         providers::from_config(&cfg).map(|client| ActiveClient {
//!             client,
//!             provider_id: "openai".to_string(),
//!             model: "gpt-4o".to_string(),
//!             effort: None,
//!         })
//!     }),
//!     "gpt-4o",
//!     tools,
//! ));
//! ```

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{Map, Value};

use crate::harness::react::ReActLoop;
use crate::harness::types as htypes;
use crate::harness::HarnessConfig;
use crate::providers;
use crate::server::state as sstate;
use crate::tools;

// ---------------------------------------------------------------------------
// Shared conversion helpers
// ---------------------------------------------------------------------------

/// Map a harness message onto the provider wire format.
///
/// The harness stores roles as plain strings (`"system"`, `"user"`,
/// `"assistant"`, `"tool"`). Unknown strings degrade to `user` rather than
/// failing the whole turn — the model still sees the content.
fn to_provider_message(m: &htypes::Message) -> providers::Message {
    let role = match m.role.as_str() {
        "system" => providers::Role::System,
        "user" => providers::Role::User,
        "assistant" => providers::Role::Assistant,
        "tool" => providers::Role::Tool,
        _ => providers::Role::User,
    };
    providers::Message {
        role,
        content: m.content.clone(),
        tool_call_id: m.tool_call_id.clone(),
        tool_calls: m
            .tool_calls
            .as_deref()
            .unwrap_or(&[])
            .iter()
            .map(|tc| providers::ToolCall {
                id: tc.id.clone(),
                name: tc.name.clone(),
                arguments: tc.arguments.clone(),
                args_error: None,
                thought_signature: tc.thought_signature.clone(),
            })
            .collect(),
        images: m
            .images
            .iter()
            .map(|img| providers::MessageImage {
                mime: img.mime.clone(),
                data_base64: img.data_base64.clone(),
            })
            .collect(),
    }
}

/// Map a harness tool schema onto a provider tool spec (native function
/// calling). `parameters` is passed through opaquely.
fn to_tool_spec(schema: &htypes::ToolSchema) -> providers::ToolSpec {
    providers::ToolSpec {
        name: schema.name.clone(),
        description: Some(schema.description.clone()),
        parameters: schema.parameters.clone(),
    }
}

/// Map a provider completion onto the harness's structured response.
fn to_llm_response(resp: providers::ChatResponse) -> htypes::LlmResponse {
    let tool_calls = resp
        .tool_calls
        .into_iter()
        .map(|tc| htypes::ParsedToolCall {
            id: tc.id,
            name: tc.name,
            arguments: tc.arguments,
            args_error: tc.args_error,
            thought_signature: tc.thought_signature,
        })
        .collect::<Vec<_>>();
    let finish_reason = resp.finish_reason.unwrap_or_else(|| {
        if tool_calls.is_empty() {
            "stop".to_string()
        } else {
            "tool_calls".to_string()
        }
    });
    htypes::LlmResponse {
        content: resp.content,
        thought: resp.thought,
        tool_calls,
        usage: resp.usage.map(|u| htypes::Usage {
            input_tokens: u.input_tokens,
            output_tokens: u.output_tokens,
            cache_read_tokens: u.cache_read_tokens,
            cache_write_tokens: u.cache_write_tokens,
        }),
        finish_reason,
    }
}

/// Turn a registry dispatch result into model-facing text. String results
/// are used verbatim; anything else is compact JSON. `null` becomes empty.
fn stringify_output(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        _ => serde_json::to_string(v).unwrap_or_default(),
    }
}

/// True when the dispatch result is the registry's error envelope
/// (`{"error": ...}`) — i.e. an unknown tool or a tool-level failure.
fn is_error_envelope(v: &Value) -> bool {
    matches!(
        v,
        Value::Object(map) if map.get("error").is_some_and(|e| !e.is_null())
    )
}

/// Extract the message from an error envelope, for `Err` paths.
fn envelope_message(v: &Value) -> String {
    match v {
        Value::Object(map) => map
            .get("error")
            .map(stringify_output)
            .unwrap_or_else(|| "tool failed".to_string()),
        _ => stringify_output(v),
    }
}

// ---------------------------------------------------------------------------
// 1. providers::LlmClient -> harness::types::LlmClient
// ---------------------------------------------------------------------------

/// Adapts any provider client ([`providers::LlmClient`]) to the harness's
/// [`htypes::LlmClient`] seam.
///
/// The required `complete` is a plain text round-trip; `complete_with_tools`
/// is overridden to use the provider's **native** function calling, so the
/// ReAct loop gets real tool calls instead of the fenced-` ```toolcall `
/// text protocol. Provider errors become [`htypes::AgentError::Llm`]; API
/// keys are never included (provider error types already scrub them).
pub struct ProviderLlmAdapter {
    client: Box<dyn providers::LlmClient>,
    /// Model id placed on every [`providers::ChatRequest`].
    model: String,
    /// Per-provider reasoning effort (Settings → Providers). `None` means
    /// the provider default — nothing is sent.
    effort: Option<providers::EffortLevel>,
    /// Prompt-cache routing key placed on every request (OpenAI's
    /// `prompt_cache_key`, gated client-side to endpoints known to
    /// accept it). Scoped per bot so all of a bot's turns — which
    /// share the same long stable prefix — route to the same cache.
    cache_key: Option<String>,
}

/// One parsed provider stream payload. Two wire dialects exist:
/// the tagged `StreamEvent` JSON (`{"type":"token","text":...}`,
/// used by every accumulator on the shared `EventQueue`) and the
/// legacy hand-rolled shapes (`{"token": "..."}`, `{"done": true}`)
/// from the Antigravity/Codex accumulators. Both are accepted —
/// the previous chitchat parser understood only the legacy shape
/// and silently dropped every token from tagged-dialect providers
/// (OpenAI, Anthropic, Gemini, Custom...), yielding empty replies.
#[derive(Debug)]
pub(crate) enum ParsedStreamEvent {
    Token(String),
    Reasoning(String),
    ToolCalls(Vec<providers::ToolCall>),
    Done(Option<providers::Usage>, Option<String>),
    Other,
}

pub(crate) fn parse_stream_event(payload: &str) -> ParsedStreamEvent {
    if let Ok(ev) = providers::StreamEvent::from_json(payload) {
        return match ev {
            providers::StreamEvent::Token { text } => ParsedStreamEvent::Token(text),
            providers::StreamEvent::ToolCalls { calls } => ParsedStreamEvent::ToolCalls(calls),
            providers::StreamEvent::Done { usage, thought } => {
                ParsedStreamEvent::Done(usage, thought)
            }
            providers::StreamEvent::Reasoning { text } => ParsedStreamEvent::Reasoning(text),
        };
    }
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(payload) {
        if let Some(t) = v.get("token").and_then(|x| x.as_str()) {
            return ParsedStreamEvent::Token(t.to_string());
        }
        if v.get("done").and_then(|x| x.as_bool()) == Some(true) {
            return ParsedStreamEvent::Done(None, None);
        }
    }
    ParsedStreamEvent::Other
}

/// Text fragments that mean the conversation outgrew the model's
/// context window (provider wordings differ; all are unambiguous).
const CONTEXT_OVERFLOW_PATTERNS: &[&str] = &[
    "context length",
    "context window",
    "prompt is too long",
    "too many tokens",
    "maximum context",
    "context_length_exceeded",
    "input is too long",
    "exceeds the maximum number of tokens",
];

/// Classify a structured provider error into an [`htypes::LlmError`]
/// — the ONE place provider failures gain their kind. Presentation
/// (routes) reads the kind; it never re-parses raw text.
pub fn llm_error_from_provider(
    e: &providers::ProviderError,
    provider_id: &str,
) -> htypes::LlmError {
    let raw = e.to_string();
    let lower = raw.to_lowercase();
    let status = e.status();
    let mut kind = htypes::LlmErrorKind::Other;
    let mut quota_reset_at: Option<i64> = None;

    if crate::proxy::fallback::is_hard_dead(&raw) {
        kind = htypes::LlmErrorKind::AuthDead;
    } else if CONTEXT_OVERFLOW_PATTERNS.iter().any(|p| lower.contains(p)) {
        kind = htypes::LlmErrorKind::ContextOverflow;
    } else {
        match e {
            providers::ProviderError::Timeout => kind = htypes::LlmErrorKind::Timeout,
            providers::ProviderError::Http(_) => kind = htypes::LlmErrorKind::Network,
            _ => {}
        }
        if kind == htypes::LlmErrorKind::Other {
            match status {
                Some(429) => {
                    // Quota wording (or a known quota block) upgrades a
                    // plain rate limit to QuotaExhausted + reset time.
                    let snap = crate::providers::plan_usage::snapshot_for(provider_id);
                    let earliest = snap.as_ref().and_then(|s| {
                        let mut times: Vec<i64> =
                            s.windows.iter().filter_map(|w| w.resets_at).collect();
                        times.extend(s.models.iter().filter_map(|m| {
                            m.resets_at.as_deref().and_then(|r| {
                                chrono::DateTime::parse_from_rfc3339(r)
                                    .ok()
                                    .map(|dt| dt.timestamp())
                            })
                        }));
                        let now = chrono::Utc::now().timestamp();
                        times.into_iter().filter(|t| *t > now).min()
                    });
                    if lower.contains("quota") || earliest.is_some() {
                        kind = htypes::LlmErrorKind::QuotaExhausted;
                        quota_reset_at = earliest;
                    } else {
                        kind = htypes::LlmErrorKind::RateLimited;
                    }
                }
                Some(404) => kind = htypes::LlmErrorKind::ModelNotFound,
                _ => {
                    if lower.contains("model") && lower.contains("not found") {
                        kind = htypes::LlmErrorKind::ModelNotFound;
                    }
                }
            }
        }
    }

    htypes::LlmError {
        kind,
        status,
        retry_after: e.retry_after(),
        quota_reset_at,
        provider: Some(provider_id.to_string()),
        raw,
    }
}

impl ProviderLlmAdapter {
    pub fn new(client: Box<dyn providers::LlmClient>, model: impl Into<String>) -> Self {
        Self {
            client,
            model: model.into(),
            effort: None,
            cache_key: None,
        }
    }

    pub fn with_effort(mut self, effort: Option<providers::EffortLevel>) -> Self {
        self.effort = effort;
        self
    }

    pub fn with_cache_key(mut self, cache_key: Option<String>) -> Self {
        self.cache_key = cache_key;
        self
    }

    /// The wrapped provider client (e.g. for `provider_id` / `stream`).
    pub fn inner(&self) -> &dyn providers::LlmClient {
        &*self.client
    }

    fn request(
        &self,
        messages: &[htypes::Message],
        schemas: &[htypes::ToolSchema],
    ) -> providers::ChatRequest {
        // The prompt-cache boundary rides on the leading system
        // message (marked by the ReAct loop after ToolDeck seating,
        // or by the chitchat builder from the composer's offset).
        // The first system message starts at offset 0 of the joined
        // system text, so its mark is already in joined-text
        // coordinates.
        let system_cache_boundary = messages
            .iter()
            .find(|m| m.role == "system")
            .and_then(|m| m.cache_boundary);
        providers::ChatRequest {
            model: self.model.clone(),
            messages: messages.iter().map(to_provider_message).collect(),
            max_tokens: None,
            temperature: None,
            tools: if schemas.is_empty() {
                None
            } else {
                Some(schemas.iter().map(to_tool_spec).collect())
            },
            effort: self.effort,
            system_cache_boundary,
            cache_key: self.cache_key.clone(),
        }
    }
}

#[async_trait]
impl htypes::LlmClient for ProviderLlmAdapter {
    fn model_id(&self) -> Option<String> {
        Some(self.model.clone())
    }

    async fn complete(&self, messages: &[htypes::Message]) -> Result<String, htypes::AgentError> {
        let req = self.request(messages, &[]);
        let resp = self
            .client
            .complete(&req)
            .await
            .map_err(|e| {
                htypes::AgentError::Llm(llm_error_from_provider(&e, self.client.provider_id()))
            })?;
        Ok(resp.content)
    }

    async fn complete_with_tools(
        &self,
        messages: &[htypes::Message],
        tools: &[htypes::ToolSchema],
    ) -> Result<htypes::LlmResponse, htypes::AgentError> {
        let req = self.request(messages, tools);
        let resp = self
            .client
            .complete(&req)
            .await
            .map_err(|e| {
                htypes::AgentError::Llm(llm_error_from_provider(&e, self.client.provider_id()))
            })?;
        Ok(to_llm_response(resp))
    }

    async fn stream_with_tools(
        &self,
        messages: &[htypes::Message],
        tools: &[htypes::ToolSchema],
        token_tx: Option<&tokio::sync::mpsc::UnboundedSender<htypes::TurnPhase>>,
    ) -> Result<htypes::LlmResponse, htypes::AgentError> {
        use futures_util::StreamExt;
        // Codex's stream accumulator is text-only: with tools in play
        // the reliable path is the plain call (its stream still serves
        // no-tools turns such as the final synthesis).
        if !tools.is_empty() && self.client.provider_id() == "codex-oauth" {
            return self.complete_with_tools(messages, tools).await;
        }
        let req = self.request(messages, tools);
        let mut stream = match self.client.stream(&req).await {
            Ok(s) => s,
            // A provider that cannot open a stream gets the plain call
            // rather than a failed turn.
            Err(_) => return self.complete_with_tools(messages, tools).await,
        };
        let mut content = String::new();
        let mut reasoning = String::new();
        let mut calls: Vec<providers::ToolCall> = Vec::new();
        let mut usage = None;
        let mut thought = None;
        let mut saw_event = false;
        while let Some(item) = stream.next().await {
            let payload = match item {
                Ok(payload) => payload,
                Err(e) => {
                    // H4: a mid-stream error after real content was
                    // emitted must NOT be swallowed — returning the
                    // truncated content as Ok would present a cut-off
                    // answer as a completed turn. Propagate it so the
                    // harness reacts honestly. An error arriving
                    // BEFORE any token/tool-call event keeps the old
                    // behaviour: stop consuming and let the no-event
                    // fallback below (`complete_with_tools`) engage,
                    // exactly as an empty stream does.
                    if saw_event {
                        return Err(htypes::AgentError::Llm(llm_error_from_provider(
                            &e,
                            self.client.provider_id(),
                        )));
                    }
                    break;
                }
            };
            match parse_stream_event(&payload) {
                ParsedStreamEvent::Token(t) => {
                    saw_event = true;
                    content.push_str(&t);
                    if let Some(tx) = token_tx {
                        let _ = tx.send(htypes::TurnPhase::with_detail("token", &t));
                    }
                }
                ParsedStreamEvent::Reasoning(t) => {
                    // The model's thinking streams to the UI as its
                    // own phase — it is NOT part of the answer text.
                    reasoning.push_str(&t);
                    if let Some(tx) = token_tx {
                        let _ = tx.send(htypes::TurnPhase::with_detail("reasoning_token", &t));
                    }
                }
                ParsedStreamEvent::ToolCalls(c) => {
                    saw_event = true;
                    calls = c;
                }
                ParsedStreamEvent::Done(u, th) => {
                    usage = u;
                    thought = th;
                }
                ParsedStreamEvent::Other => {}
            }
        }
        if !saw_event && content.is_empty() && calls.is_empty() {
            // The stream produced nothing usable — don't hand the loop
            // an empty reply; do the plain call instead.
            return self.complete_with_tools(messages, tools).await;
        }
        // Prefer the provider's own final thought (Done event);
        // otherwise use the reasoning streamed along the way.
        let thought = thought.or_else(|| {
            if reasoning.is_empty() {
                None
            } else {
                Some(reasoning)
            }
        });
        Ok(to_llm_response(providers::ChatResponse {
            content,
            thought,
            tool_calls: calls,
            usage,
            finish_reason: None,
        }))
    }
}

// ---------------------------------------------------------------------------
// 2. tools::ToolRegistry -> harness::types::ToolExecutor
// ---------------------------------------------------------------------------

/// Adapts the core [`tools::ToolRegistry`] to the harness's
/// [`htypes::ToolExecutor`] seam, so [`ReActLoop`][crate::harness::react::ReActLoop]
/// can drive the real built-in tools.
///
/// Tool-level failures (including unknown tools) are returned as
/// [`htypes::ToolResult`] with `is_error: true` — the harness contract
/// reserves `Err` for the executor itself breaking, which a pure in-memory
/// dispatch cannot do.
#[derive(Clone)]
pub struct RegistryToolExecutor {
    registry: Arc<tools::ToolRegistry>,
    /// Tools this turn must not run even if called (per-turn routing
    /// gates, e.g. `deep_research` on a quick-lookup turn). A blocked
    /// call returns an error envelope steering the model to the allowed
    /// alternative instead of executing.
    blocked: Vec<String>,
}

impl RegistryToolExecutor {
    pub fn new(registry: Arc<tools::ToolRegistry>) -> Self {
        Self {
            registry,
            blocked: Vec::new(),
        }
    }

    pub fn with_blocked(mut self, blocked: Vec<String>) -> Self {
        self.blocked = blocked;
        self
    }
}

#[async_trait]
impl htypes::ToolExecutor for RegistryToolExecutor {
    async fn execute(&self, call: &htypes::ToolCall) -> Result<htypes::ToolResult, htypes::AgentError> {
        if self.blocked.iter().any(|b| b == &call.name) {
            let out = serde_json::json!({
                "error": format!(
                    "'{}' is disabled for this turn by the search router (quick lookup). Use web_search / web_fetch instead.",
                    call.name
                )
            });
            return Ok(htypes::ToolResult {
                tool_call_id: call.id.clone(),
                name: call.name.clone(),
                output: stringify_output(&out),
                is_error: true,
            });
        }
        let out = self
            .registry
            .dispatch(&call.name, call.arguments.clone())
            .await;
        Ok(htypes::ToolResult {
            tool_call_id: call.id.clone(),
            name: call.name.clone(),
            output: stringify_output(&out),
            is_error: is_error_envelope(&out),
        })
    }
}

// ---------------------------------------------------------------------------
// 3. tools::ToolRegistry -> server::state::ToolRegistry
// ---------------------------------------------------------------------------

/// Adapts the core [`tools::ToolRegistry`] to the server's
/// [`sstate::ToolRegistry`] trait, so `/api/tools` and `/api/tools/run`
/// expose the real built-in tools instead of the empty default.
///
/// The `group` in [`sstate::ToolInfo`] is the toolset name the tool was
/// registered under (`"file"`, `"terminal"`, `"web"`, `"data"`, `"system"`,
/// or `""` for ad-hoc registrations).
#[derive(Clone)]
pub struct ServerToolRegistry {
    registry: Arc<tools::ToolRegistry>,
    /// tool name -> toolset name, resolved once at construction.
    groups: Arc<std::collections::HashMap<String, String>>,
}

impl ServerToolRegistry {
    pub fn new(registry: Arc<tools::ToolRegistry>) -> Self {
        let mut groups = std::collections::HashMap::new();
        for toolset in registry.toolset_names() {
            for name in registry.tools_in_toolset(&toolset) {
                groups.entry(name).or_insert(toolset.clone());
            }
        }
        Self {
            registry,
            groups: Arc::new(groups),
        }
    }

    /// The underlying core registry.
    pub fn inner(&self) -> &tools::ToolRegistry {
        &self.registry
    }
}

impl sstate::ToolRegistry for ServerToolRegistry {
    fn list_tools(&self) -> Vec<sstate::ToolInfo> {
        self.registry
            .tool_names()
            .into_iter()
            .filter_map(|name| {
                let tool = self.registry.get(&name)?;
                Some(sstate::ToolInfo {
                    group: self.groups.get(&name).cloned().unwrap_or_default(),
                    name,
                    description: tool.description().to_string(),
                })
            })
            .collect()
    }

    fn run_tool(
        &self,
        name: &str,
        args: &Map<String, Value>,
    ) -> sstate::BoxFuture<'_, Result<String, String>> {
        let registry = self.registry.clone();
        let name = name.to_string();
        let args = Value::Object(args.clone());
        Box::pin(async move {
            let out = registry.dispatch(&name, args).await;
            if is_error_envelope(&out) {
                Err(envelope_message(&out))
            } else {
                Ok(stringify_output(&out))
            }
        })
    }
}

// ---------------------------------------------------------------------------
// 4. WiredHarness: server::state::Harness over the real loop + tools
// ---------------------------------------------------------------------------

/// Build the tool schemas for one turn, honoring the bot's tool filter
/// ([`sstate::BotTools`]) — the server-side equivalent of Python's
/// `_resolve_bot_context` tool pruning.
/// Check that a tool's parameters schema is valid JSON Schema for LLM APIs.
/// Returns `true` when the schema has `"type": "object"` and all properties
/// use valid JSON Schema types. Invalid schemas cause 400 errors from
/// providers (e.g. "Invalid value at 'request.tools[N].parameters'").
fn is_valid_tool_schema(schema: &serde_json::Value) -> bool {
    const VALID_TYPES: &[&str] = &[
        "string", "number", "integer", "boolean", "array", "object", "null",
    ];
    let obj = match schema.as_object() {
        Some(o) => o,
        None => return false,
    };
    if obj.get("type").and_then(|v| v.as_str()) != Some("object") {
        return false;
    }
    let props = match obj.get("properties") {
        Some(p) => match p.as_object() {
            Some(m) => m,
            None => return false,
        },
        None => return false,
    };
    for (_pname, pspec) in props {
        let pobj = match pspec.as_object() {
            Some(o) => o,
            None => return false,
        };
        match pobj.get("type").and_then(|v| v.as_str()) {
            Some(t) if VALID_TYPES.contains(&t) => {}
            _ => return false,
        }
    }
    true
}

pub(crate) fn schemas_for_registry(
    registry: &tools::ToolRegistry,
    filter: &sstate::BotTools,
) -> Vec<htypes::ToolSchema> {
    schemas_for_names(registry, filter, registry.tool_names().into_iter())
}

fn schemas_for_names(
    registry: &tools::ToolRegistry,
    filter: &sstate::BotTools,
    names: impl Iterator<Item = String>,
) -> Vec<htypes::ToolSchema> {
    names
        .filter_map(|name| {
            if !filter.allows(&name) {
                return None;
            }
            let tool = registry.get(&name)?;
            let parameters = tool.schema();
            // Defense in depth: never send an invalid schema to the LLM —
            // one bad tool breaks the entire request (HTTP 400).
            if !is_valid_tool_schema(&parameters) {
                eprintln!(
                    "[dias-core] WARNING: tool '{name}' has an invalid parameters schema, skipping it for this turn"
                );
                return None;
            }
            Some(htypes::ToolSchema {
                name,
                description: tool.description().to_string(),
                parameters,
            })
        })
        .collect()
}

/// A [`sstate::Harness`] that runs the real [`ReActLoop`] over a real
/// provider client and the real tool registry.
///
/// The provider client is built per turn by `make_client`, so API keys and
/// model selection stay the app layer's business (e.g. read from the
/// server's [`sstate::ProviderRegistry`]); this module never touches
/// config files or environment variables.
///
/// Notes / deliberate limits:
/// - Every strategy (`auto`, `react`, `dag`, `mass`) runs the
///   ReAct loop; the result is labelled `"react"` honestly. (The
///   DAG/Brain orchestration layer was removed on 2026-10-21 — it
///   was never wired into this path.)
/// - Turns are stateless across calls: a fresh [`ReActLoop`] is built per
///   turn (the server already serializes turns with its turn lock, and
///   session restore is the storage worker's job).
/// - A missing/broken client factory maps to [`sstate::TurnError::Failed`];
///   the route answers 500 `"chat turn failed"` exactly like Python's
///   brain-error branch.
/// A freshly-built provider client plus the per-turn metadata the harness
/// needs: the provider id (for usage/cost records) and the provider's
/// configured reasoning effort (Settings → Providers, never a global).
pub struct ActiveClient {
    pub client: Box<dyn providers::LlmClient>,
    pub provider_id: String,
    pub model: String,
    pub effort: Option<providers::EffortLevel>,
}

/// Per-turn budget override (P2, work-until-done): a task-local a
/// long-run executor installs around ONE turn so the ReAct loop
/// runs with a bigger step budget and a watchdog total cap equal
/// to the run's budget instead of the defaults. No scope installed
/// → the turn is configured exactly as before (this mechanism is
/// invisible to every ordinary turn).
#[derive(Debug, Clone, Copy, Default)]
pub struct TurnBudgetOverride {
    /// Replaces the effort-derived `max_turns` when set.
    pub max_turns: Option<usize>,
    /// Replaces the watchdog's total cap (seconds) when set; the
    /// no-progress window keeps its default.
    pub watchdog_total_secs: Option<u64>,
}

tokio::task_local! {
    /// The current turn's budget override, when its executor
    /// installed one (see [`with_turn_budget`]).
    pub static TURN_BUDGET: TurnBudgetOverride;
}

/// Run `fut` with a per-turn budget override installed for every
/// turn started inside it.
pub async fn with_turn_budget<F: std::future::Future>(
    budget: TurnBudgetOverride,
    fut: F,
) -> F::Output {
    TURN_BUDGET.scope(budget, fut).await
}

/// Which autonomous engine opened a turn, when one did. Ordinary
/// owner turns carry no kind: the distinction is what scopes the
/// repeat guard's enforcement (see [`scoped_loop_guard_mode`]) and
/// the broker's sticky payment denial to self-started work only —
/// a chat turn the owner is watching keeps the historical
/// behaviour byte-identical.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutonomousTurnKind {
    /// A Goal Runner continuation turn.
    GoalRunner,
    /// A work-until-done long run.
    LongRun,
    /// A post-meeting follow-up turn (summary + notify_owner).
    Meeting,
}

tokio::task_local! {
    /// The autonomous engine that opened the current turn, when
    /// its executor installed one (see [`with_autonomous_turn`]).
    pub static AUTONOMOUS_TURN: AutonomousTurnKind;
}

/// Run `fut` with an autonomous-turn scope installed for every
/// turn started inside it. The Goal Runner continuation and the
/// long-run executor wrap their turn call in this; nothing else
/// does, so `autonomous_turn_kind()` is `None` on every ordinary
/// turn.
pub async fn with_autonomous_turn<F: std::future::Future>(
    kind: AutonomousTurnKind,
    fut: F,
) -> F::Output {
    AUTONOMOUS_TURN.scope(kind, fut).await
}

/// The autonomous engine that opened the current turn, if any.
pub fn autonomous_turn_kind() -> Option<AutonomousTurnKind> {
    AUTONOMOUS_TURN.try_with(|k| *k).ok()
}

/// The loop guard mode a turn actually runs with. The resolved
/// setting stays the owner's word — except that an autonomous
/// turn under `shadow` is promoted to `active`: a bot working
/// unattended is exactly the case the guard's ladder exists for,
/// and nobody is watching its shadow logs. An explicit `off`
/// still wins over the promotion, and `active` stays `active`.
pub fn scoped_loop_guard_mode(
    resolved: crate::harness::loop_guard::LoopGuardMode,
    autonomous: bool,
) -> crate::harness::loop_guard::LoopGuardMode {
    use crate::harness::loop_guard::LoopGuardMode;
    match (autonomous, resolved) {
        (true, LoopGuardMode::Shadow) => LoopGuardMode::Active,
        _ => resolved,
    }
}

pub struct WiredHarness {
    make_client: Arc<
        dyn Fn() -> Result<ActiveClient, providers::ProviderError> + Send + Sync,
    >,
    /// Optional factory for per-bot provider overrides:
    /// `(provider_id, model_override) -> client`.
    make_client_for: Option<
        Arc<
            dyn Fn(&str, Option<&str>) -> Result<ActiveClient, providers::ProviderError>
                + Send
                + Sync,
        >,
    >,
    model: String,
    registry: Arc<tools::ToolRegistry>,
    max_turns: usize,
    /// Session retention for deferred tool loading (ToolDeck):
    /// tool names a conversation's earlier turns discovered via
    /// `search_tools`, keyed by session id. Loops are built fresh
    /// per turn, so this store is the only place a discovery can
    /// outlive its turn: `run_react_turn` seeds the new loop's deck
    /// from here and harvests the loop's discoveries back at turn
    /// end. Retention is a cache, not state — see
    /// [`WiredHarness::record_discovered_tools`] for the bounds.
    discovered_tools: Mutex<HashMap<String, Vec<String>>>,
}

/// Bounds for the per-session discovered-tool retention store on
/// [`WiredHarness`] (see `record_discovered_tools`).
const MAX_RETAINED_TOOLS_PER_SESSION: usize = 8;
const MAX_RETAINED_SESSIONS: usize = 1024;

/// Effective ReAct turn cap for a turn, scaled by the provider's
/// configured reasoning effort.
///
/// Higher effort means the model is expected to do deeper, longer
/// work, so it gets a higher turn floor: Low → 6, Medium → 10,
/// High → 16. With no effort configured (`None`), the base cap is
/// used unchanged. The result is `max(base, effort_cap)`, so an
/// explicit [`WiredHarness::with_max_turns`] override always stays
/// a floor and is never lowered by the effort setting.
pub(crate) fn effective_max_turns(base: usize, effort: Option<providers::EffortLevel>) -> usize {
    let effort_cap = match effort {
        Some(providers::EffortLevel::Low) => 6,
        Some(providers::EffortLevel::Medium) => 10,
        Some(providers::EffortLevel::High) => 16,
        None => return base,
    };
    base.max(effort_cap)
}

impl WiredHarness {
    pub fn new(
        make_client: Arc<
            dyn Fn() -> Result<ActiveClient, providers::ProviderError> + Send + Sync,
        >,
        model: impl Into<String>,
        registry: Arc<tools::ToolRegistry>,
    ) -> Self {
        Self {
            make_client,
            make_client_for: None,
            model: model.into(),
            registry,
            max_turns: 6,
            discovered_tools: Mutex::new(HashMap::new()),
        }
    }

    /// Tool names earlier turns of this session discovered (the
    /// seed for a new loop's deck). Empty for a fresh session.
    fn discovered_for_session(&self, session_id: &str) -> Vec<String> {
        self.discovered_tools
            .lock()
            .unwrap()
            .get(session_id)
            .cloned()
            .unwrap_or_default()
    }

    /// Merge a finished turn's discoveries into the session store.
    ///
    /// Retention rule: the union of a session's discoveries, in
    /// first-discovery order, kept for the life of the process.
    /// Two bounds keep the cache honest: at most
    /// [`MAX_RETAINED_TOOLS_PER_SESSION`] names per session (the
    /// oldest discoveries are evicted first — a session that keeps
    /// discovering new tools re-discovers cheaply), and when the
    /// store grows past [`MAX_RETAINED_SESSIONS`] sessions it is
    /// cleared wholesale rather than LRU-tracked. Neither bound can
    /// widen a bot's reach: the deck's seed step filters names
    /// against the loop's own scoped list.
    fn record_discovered_tools(&self, session_id: &str, names: &[String]) {
        if names.is_empty() {
            return;
        }
        let mut store = self.discovered_tools.lock().unwrap();
        if store.len() > MAX_RETAINED_SESSIONS && !store.contains_key(session_id) {
            store.clear();
        }
        let entry = store.entry(session_id.to_string()).or_default();
        for name in names {
            if !entry.contains(name) {
                entry.push(name.clone());
            }
        }
        if entry.len() > MAX_RETAINED_TOOLS_PER_SESSION {
            let excess = entry.len() - MAX_RETAINED_TOOLS_PER_SESSION;
            entry.drain(..excess);
        }
    }

    /// Override the ReAct turn cap (default 6, mirroring the Python loop).
    pub fn with_max_turns(mut self, max_turns: usize) -> Self {
        self.max_turns = max_turns.max(1);
        self
    }

    /// Run one turn and map the harness result onto the server's contract.
    /// Fast path for simple chitchat: a single direct LLM call, no ReAct
    /// loop, no tools. This is what makes "chào em" reply in ~1s instead
    /// of 5s+ through the full agent loop.
    ///
    /// Returns the turn result plus the usage the provider reported for
    /// the call (`None` when it reported none — e.g. a legacy
    /// `{"done":true}` stream end). The caller writes it to the usage
    /// ledger exactly like an agent turn; nothing is recorded for the
    /// `None` case, so a fast-path turn never fabricates token counts.
    async fn run_chitchat_turn(
        &self,
        adapter: &ProviderLlmAdapter,
        req: &sstate::TurnRequest,
    ) -> Result<(sstate::TurnResult, Option<htypes::Usage>), sstate::TurnError> {
        use htypes::Message;
        let mut messages = Vec::new();
        if let Some(sys) = &req.system_prompt {
            let mut m = Message::system(sys.clone());
            // Same prompt-cache boundary the ReAct path marks: the
            // composed prompt's stable region ends at
            // `tool_index_at` (the fast path seats no deck index).
            m.cache_boundary = req.tool_index_at;
            messages.push(m);
        }
        messages.push(Message::system(CHITCHAT_HONESTY_RULE.to_string()));
        // The prompt already contains recent history (history_block).
        let mut opening = Message::user(req.prompt.clone());
        opening.images = req.images.clone();
        messages.push(opening);
        // True token streaming through the same path the agent loop
        // uses: tokens (and reasoning) flow to the UI as TurnPhase
        // events on the request's progress channel.
        use crate::harness::types::LlmClient as _;
        let resp = match crate::harness::cancel::await_cancellable(
            adapter.stream_with_tools(&messages, &[], req.progress.as_ref()),
        )
        .await
        {
            Some(r) => r.map_err(|e| match e {
                htypes::AgentError::Llm(le) => sstate::TurnError::FailedWithLlm {
                    msg: format!("chitchat turn failed: LLM call failed: {le}"),
                    err: le,
                },
                other => sstate::TurnError::Failed(format!("chitchat turn failed: {other}")),
            })?,
            None => {
                // Stopped mid-generation: no reply text, flagged in
                // errors so the route/UI can settle as "stopped"
                // instead of showing an empty answer.
                let mut errors = Map::new();
                errors.insert(
                    "cancelled".to_string(),
                    serde_json::Value::String("cancelled".to_string()),
                );
                return Ok((
                    sstate::TurnResult {
                        reply: String::new(),
                        strategy: "chitchat".to_string(),
                        errors,
                    },
                    None,
                ));
            }
        };
        Ok((
            sstate::TurnResult {
                reply: resp.content.trim().to_string(),
                strategy: "chitchat".to_string(),
                errors: Map::new(),
            },
            resp.usage,
        ))
    }

    /// Set the per-bot provider factory. Called once at startup.
    pub fn with_client_for(
        mut self,
        f: Arc<
            dyn Fn(&str, Option<&str>) -> Result<ActiveClient, providers::ProviderError>
                + Send
                + Sync,
        >,
    ) -> Self {
        self.make_client_for = Some(f);
        self
    }

    async fn run_react_turn(
        &self,
        mut req: sstate::TurnRequest,
    ) -> Result<sstate::TurnResult, sstate::TurnError> {
        // Live computer state: append the "right now" addendum to
        // the turn's system prompt before the chitchat/ReAct split,
        // so BOTH paths see it. This seam is async and runs once per
        // turn with `req.bot_id` in hand — `resolve_bot_context`
        // (sync, ~10 call sites) can only contribute disk truth.
        // The panel drives the host desktop, not the bot's Chromium profile.
        let owner_input = tools::retrieval::OWNER_INPUT.try_with(|input| {
            req.prompt.ends_with(input).then(|| input.clone())
        }).ok().flatten();
        let sky_input = owner_input.as_deref().and_then(|s| s.strip_prefix("[Skydive session]"));
        let skydive = if sky_input.is_some() {
            crate::tools::desktop::skydive_teach_for(req.bot_id.as_deref())
        } else {
            None
        };
        let computer_signal = skydive.is_none() && enrich_with_computer_state(&mut req).await;
        // Per-bot provider/model override: this bot calls its own provider.
        let active = match (&req.provider_override, &self.make_client_for) {
            (Some(ov), Some(factory)) => factory(&ov.provider_id, ov.model.as_deref())
                .map_err(|e| {
                    sstate::TurnError::Failed(format!(
                        "bot provider '{}' unavailable: {e}",
                        ov.provider_id
                    ))
                })?,
            _ => (self.make_client)().map_err(|e| {
                sstate::TurnError::Failed(format!("LLM provider unavailable: {e}"))
            })?,
        };
        // Model resolution:
        // - Per-bot override: use the bot's provider model (stored in
        //   ActiveClient by client_from_provider_entry).
        // - Global: the factory re-reads the provider config on every
        //   turn, so the SAVED model wins — a provider/model switch in
        //   Settings takes effect on the next turn, no restart. The
        //   construction-time model is only a fallback for factories
        //   that report no model, then the client's own default.
        let has_override = req.provider_override.is_some();
        let model = resolve_turn_model(
            has_override,
            &active.model,
            &self.model,
            active.client.default_model(),
        );
        let provider_id = active.provider_id.clone();
        let adapter = ProviderLlmAdapter::new(active.client, model.clone())
            .with_effort(active.effort)
            // Prompt-cache routing key: every turn of one bot shares
            // the same long stable prefix, so a per-bot key routes
            // them to the same provider cache (see
            // `ChatRequest::cache_key`). The bot-less main chat gets
            // its own key — its prefix is the shared base prompt.
            .with_cache_key(Some(match req.bot_id.as_deref() {
                Some(b) if skydive.is_some() => format!("dias-skydive-{b}"),
                Some(b) if !b.is_empty() => format!("dias-bot-{b}"),
                _ => "dias-main".to_string(),
            }));
        // Fast path: simple chitchat skips the ReAct loop entirely.
        // There is NO manual mode any more (the Chat / Cowork
        // composer toggle was removed): the bot reads the
        // prompt and routes itself. Chitchat (is_chitchat) takes the
        // fast path; EVERYTHING else runs the agent loop with tools.
        // Two signals escalate even a chat-shaped prompt, because the
        // fast path has no tools and could only answer from stale
        // memory:
        // 1. a question that needs LIVE external data (today's
        //    trending repos, news, prices, weather, a URL to read);
        // 2. a prompt the research router scores Deep — explicit
        //    research/comparison intent in ANY supported language
        //    (classify_research_depth's markers are multilingual;
        //    before this exception existed, a French research request
        //    silently stayed on the tool-less fast path because
        //    needs_live_data's markers were Vietnamese/English only).
        let needs_live = needs_live_data(&req.prompt);
        let depth = classify_research_depth(&req.prompt);
        let wants_deep = depth == ResearchDepth::Deep;
        // `req.force_agent`: the caller pinned this turn to the agent
        // path (Primary Bot turns, §10.2-S4 — the primary must always
        // be able to call `dm_bot`, and the fast path has no tools).
        let force_agent = needs_live || wants_deep || req.force_agent;
        let quick = !force_agent && is_chitchat(&req.prompt);
        // Classify before retrieval: document text must not route tools or change the cache prefix.
        let system_prompt = if quick { None } else { react_system_prompt(&req) };
        let query = sky_input.and_then(|s| s.split_once("\n\nInstruction: ").map(|(_, q)| q))
            .or(owner_input.as_deref());
        let mut evidence = String::new();
        if let (Some(input), Some(q)) = (&owner_input, query.filter(|_| req.tools.allows("search_knowledge"))) {
            evidence = tools::knowledge::owner_evidence(q).await;
            req.prompt.insert_str(req.prompt.len() - input.len(), &evidence);
        }
        if quick {
            let (mut result, usage) = self.run_chitchat_turn(&adapter, &req).await?;
            if let Some(q) = query {
                tools::retrieval::flag_gaps(&mut result.reply, q, &evidence, &[], false);
            }
            // Persistent usage/cost ledger: the fast path records with
            // the same call as the ReAct path below — one record per
            // turn, built from the provider-reported usage of the single
            // direct call — so chitchat turns stop consuming tokens
            // invisibly. Best-effort, like the agent path. When the
            // provider reported no usage, nothing is recorded (never
            // fabricated zeros); `record_usage` also skips a 0/0 report.
            if let Some(usage) = usage {
                crate::server::usage::record_usage(
                    &provider_id,
                    &model,
                    usage.input_tokens,
                    usage.output_tokens,
                    usage.cache_read_tokens,
                    usage.cache_write_tokens,
                    req.bot_id.as_deref(),
                    Some(&req.session_id),
                );
            }
            return Ok(result);
        }
        let llm: Arc<dyn htypes::LlmClient> = Arc::new(adapter);
        // Search routing (classify_research_depth, computed above):
        // a quick-lookup turn physically loses the deep_research
        // tool — in its schemas AND at the executor — so a one-fact
        // question can never inflate into a minute-long research run,
        // whatever the model prefers.
        let blocked: Vec<String> = if depth == ResearchDepth::Quick
            && !matches!(req.tools, sstate::BotTools::Allow(_))
        {
            vec!["deep_research".to_string()]
        } else {
            Vec::new()
        };
        let executor: Arc<dyn htypes::ToolExecutor> = Arc::new(
            RegistryToolExecutor::new(self.registry.clone()).with_blocked(blocked),
        );

        // P2: a long-run executor may have installed a per-turn
        // budget override around this turn; absent one, the
        // configuration is exactly the historical default.
        let turn_budget = TURN_BUDGET.try_with(|b| *b).unwrap_or_default();
        // Scoped repeat guard: a turn an autonomous engine opened
        // (Goal Runner continuation, long run) enforces the loop
        // guard even when the owner's setting is shadow — see
        // `scoped_loop_guard_mode`. Ordinary turns are untouched.
        let autonomous = autonomous_turn_kind().is_some();
        let config = HarnessConfig {
            max_turns: turn_budget
                .max_turns
                .unwrap_or_else(|| effective_max_turns(self.max_turns, active.effort)),
            // Loop guard mode (DESIGN §9.5): read from the
            // persisted setting each turn, with the
            // `DIAS_LOOP_GUARD` env var overriding — graduating
            // shadow → active is a settings flip, not a rebuild.
            loop_guard_mode: scoped_loop_guard_mode(
                crate::harness::loop_guard::resolve_loop_guard_mode(),
                autonomous,
            ),
            // Loop guard learning (P4, DESIGN §Lớp 3): production
            // turns learn into `$DIAS_HOME/loop_guard/stats.json`.
            loop_guard_store: Some(crate::server::state::dias_home_dir()),
            session_id: req.session_id.clone(),
            system_prompt,
            tool_index_at: req.tool_index_at,
            progress: req.progress.clone(),
            initial_images: req.images.clone(),
            watchdog: turn_budget
                .watchdog_total_secs
                .map(|secs| {
                    crate::harness::watchdog::WatchdogBounds::new(
                        crate::harness::watchdog::DEFAULT_NO_PROGRESS_SECS,
                        secs,
                    )
                })
                .unwrap_or_default(),
            ..HarnessConfig::default()
        };

        let effective_tools = gate_research_tools(&req.tools, depth);
        let schemas = match skydive {
            Some(teach) => skydive_schemas(&self.registry, &effective_tools, teach),
            None => schemas_for_registry(&self.registry, &effective_tools),
        };
        // Only pre-load the browser suite when discovery is unavailable.
        let preload_browser = computer_signal
            && !schemas.iter().any(|s| s.name == crate::tools::discovery::TOOL_NAME);
        // Permission broker: brokered tool classes need the user's
        // sanction (floor / exact grants / parked card) — see
        // server::approvals. The policy is built per turn with the
        // identity this layer already holds (bot + session), which
        // is how the broker keys grants, pendings and consent.
        // Turn watchdog park oracle (BITE 1): the broker's live
        // pendings are the ground truth for "this turn is parked on
        // an approval" — the same source the ticket pump reconciles
        // blocked tickets against. While this session has a live
        // pending, the watchdog freezes its clocks.
        let park_session = req.session_id.clone();
        let park_session_for_plan = req.session_id.clone();
        let park_bot = req.bot_id.clone();
        #[cfg(windows)]
        let direct = skydive == Some(false) && !autonomous && req.images.is_empty()
            && schemas.iter().any(|s| s.name == "desktop_windows")
            && req.bot_id.as_deref().is_some_and(|id| tools::session_scope::is_owner_direct(
                id, Some(&req.session_id), tools::session_scope::context_dm_depth(),
            ));
        let mut react_loop = ReActLoop::new(llm, executor, config, schemas)
            .with_policy(Arc::new(
                crate::server::approvals::ApprovalGatePolicy::for_turn_scoped(
                    req.bot_id.clone(),
                    req.session_id.clone(),
                    autonomous,
                ),
            ))
            .with_park_check(Arc::new(move || {
                // Broker parks freeze the watchdog — and so do
                // plan-approval parks (P3): both are owner waits,
                // not stalls. A synchronous bot-to-bot DM wait is
                // the third bounded wait: the recipient's turn is
                // leashed and the exchange resolves visibly, so a
                // bot blocked on a teammate's reply is waiting, not
                // wedged (groups::dm DM-wait registry). The fourth
                // is the challenge-help wait (CAPTCHA Direction 1):
                // a fetch parked while the owner clears a human
                // check in the bot's live browser view is an owner
                // wait with the same 900s bound, not a stall
                // (tools::challenge_help wait registry).
                crate::server::approvals::pending_session_ids()
                    .iter()
                    .any(|s| s == &park_session)
                    || crate::server::plan_gate::has_pending_for_session(
                        &park_session_for_plan,
                    )
                    || park_bot
                        .as_deref()
                        .is_some_and(|b| crate::groups::dm::is_waiting_on_dm(b))
                    || park_bot.as_deref().is_some_and(|b| {
                        crate::tools::challenge_help::is_waiting_on_challenge_help(b)
                    })
            }));
        // Deferred tool loading (ToolDeck) session retention: seed
        // the deck with what earlier turns of this conversation
        // discovered recently, avoiding repeated searches.
        // Seeding can never widen reach — the deck filters the seed
        // against this turn's scoped schema list.
        if skydive.is_none() {
            react_loop.seed_discovered_tools(&turn_seed_names(
                self.discovered_for_session(&req.session_id),
                preload_browser,
            ));
        }
        #[cfg(windows)]
        let _badge = (skydive == Some(false)).then(tools::desktop::win::show_badge);
        let run = async {
            #[cfg(windows)]
            if direct {
                if let Some((names, vi)) = tools::desktop::win::quick_apps(sky_input.unwrap_or_default()).await {
                    if !crate::harness::cancel::is_cancelled() {
                        if let Some(tx) = &req.progress {
                            let _ = tx.send(htypes::TurnPhase::with_detail("tool_call", "desktop_windows · open"));
                        }
                        let step = react_loop.run_single_tool("", htypes::ToolCall {
                            id: uuid::Uuid::new_v4().to_string(), name: "desktop_windows".into(),
                            arguments: serde_json::json!({"action":"open", "apps":names}), thought_signature: None,
                        }).await;
                        let result = step.observation.as_deref().and_then(|s| serde_json::from_str::<Value>(s).ok()).unwrap_or_default();
                        let cancelled = crate::harness::cancel::is_cancelled();
                        let success = !cancelled && result["ok"] == true;
                        let answer = if cancelled { String::new() } else if success {
                            format!("{}: {}.", if vi { "Đã mở" } else { "Opened" }, names.join(", "))
                        } else {
                            let rows = result["apps"].as_array().map(|a| a.iter().map(|v| {
                                format!("{} {}", if v["status"] == "visible" { "✓" } else { "?" }, v["name"].as_str().unwrap_or_default())
                            }).collect::<Vec<_>>().join(" · ")).unwrap_or_default();
                            format!("{} {}", if vi { "Chưa xác minh được tất cả ứng dụng." } else { "Could not verify all apps." }, rows)
                        };
                        return Ok(htypes::TurnResult {
                            success, final_answer: answer, steps: vec![step], input_tokens: 0, output_tokens: 0,
                            stop_reason: if cancelled { "cancelled" } else if success { "ok" } else { "unverified" }.into(),
                            error: None,
                        });
                    }
                }
            }
            react_loop.run_turn(&req.prompt).await
        };
        #[cfg(windows)]
        let outcome = {
            tokio::pin!(run);
            tokio::select! {
                result = &mut run => result,
                _ = crate::tools::desktop::watch_takeover(), if skydive == Some(false) => run.await,
            }
        };
        #[cfg(not(windows))]
        let outcome = run.await;
        // Harvest this turn's discoveries back into the session
        // store (best-effort cache; see record_discovered_tools).
        if skydive.is_none() {
            self.record_discovered_tools(&req.session_id, &react_loop.discovered_tool_names());
        }
        // Turn end: any broker request still parked for this turn
        // (e.g. inside a detached background subagent that outlived
        // the turn) resolves to Deny — a card never outlives its
        // turn (DESIGN §3).
        crate::server::approvals::deny_turn_pendings(
            req.bot_id.as_deref().unwrap_or("main"),
            &req.session_id,
        );
        // Same teardown for a parked plan (P3): a plan approval
        // never outlives its turn either.
        crate::server::plan_gate::expire_turn_pendings(
            req.bot_id.as_deref().unwrap_or("main"),
            &req.session_id,
        );
        // Persistent usage/cost ledger: one record per turn, even on
        // failure (partial turns still spent tokens). Best-effort — a
        // failed write never fails the turn.
        let ledger = react_loop.token_ledger();
        crate::server::usage::record_usage(
            &provider_id,
            &model,
            ledger.input_tokens,
            ledger.output_tokens,
            ledger.cache_read_tokens,
            ledger.cache_write_tokens,
            req.bot_id.as_deref(),
            Some(&req.session_id),
        );
        // Evidence digest: the first programmatic consumer of the
        // turn's recorded trajectory. Computed from the steps the loop
        // actually recorded (plus the session's plan progress at turn
        // end) and persisted per session, so later verification can
        // compare the turn's claims against what it did. Best-effort,
        // like the usage record above — and recorded on failure too:
        // a failed turn's partial work is still evidence.
        {
            let plan = crate::tools::plan::load_plan(&req.session_id).and_then(|p| {
                if p.steps.is_empty() {
                    None
                } else {
                    Some(crate::harness::trajectory::PlanDigest {
                        done: p
                            .steps
                            .iter()
                            .filter(|s| s.status == "done")
                            .count(),
                        total: p.steps.len(),
                    })
                }
            });
            let (success, stop_reason) = match &outcome {
                Ok(turn) => (turn.success, turn.stop_reason.as_str()),
                Err(_) => (false, "error"),
            };
            let mut digest = react_loop
                .trajectory()
                .digest(plan, success, stop_reason);
            // IDEA 1 trace: stamp the ticket this turn executed
            // for, resolved by session through the installed ticket
            // store. Direct-chat turns resolve to None and the
            // digest serializes exactly as before (field absent).
            digest.ticket_id =
                crate::server::tickets::ticket_id_for_session(&digest.session_id);
            // Parallel-chat trace: stamp the TurnPool identity of
            // the turn that produced this digest, when the turn ran
            // under a turn-meta scope (`/api/chat` P1). Other
            // surfaces leave both fields absent, exactly as before.
            if let Some(meta) = crate::server::turn_pool::current_turn_meta() {
                digest.turn_id = Some(meta.turn_id);
                digest.seq = Some(meta.seq);
            }
            crate::server::digests::record_turn_digest(&digest);
            // Learning loop (L2): a tool that failed and later
            // succeeded in this same turn drafts a failure_fix
            // lesson for the bot. Drafts are NOT injectable until
            // the owner approves them in the Learnings queue.
            // Best-effort, like the digest itself — drafting never
            // fails the turn, and the secret shield inside
            // add_lesson refuses anything carrying a tracked secret.
            if let Some(bot_id) = req.bot_id.as_deref().filter(|b| !b.is_empty()) {
                if crate::tools::lessons::learning_enabled(bot_id) {
                    let steps: Vec<(String, Option<String>)> = react_loop
                        .trajectory()
                        .steps()
                        .iter()
                        .filter_map(|s| {
                            s.action_tool
                                .clone()
                                .map(|t| (t, s.observation.clone()))
                        })
                        .collect();
                    for draft in crate::tools::lessons::failure_fix_drafts(&req.session_id, &steps) {
                        let _ = crate::tools::lessons::add_lesson(bot_id, &draft);
                    }
                }
            }
        }
        match outcome {
            Ok(mut turn) => {
                if let Some(q) = query.filter(|_| turn.success) {
                    tools::retrieval::flag_gaps(&mut turn.final_answer, q, &evidence, &turn.steps, needs_live_data(q));
                }
                let mut errors = Map::new();
                if turn.stop_reason == "cancelled" {
                    errors.insert(
                        "cancelled".to_string(),
                        serde_json::Value::String("cancelled".to_string()),
                    );
                }
                // Watchdog cut (BITE 1): the reply IS the visible
                // cut notice; the errors map carries the stop reason
                // so ticket-born callers (cron, channel runner) can
                // stamp the outcome on their records.
                if turn.stop_reason.starts_with("watchdog") {
                    errors.insert(
                        "watchdog".to_string(),
                        serde_json::Value::String(turn.stop_reason.clone()),
                    );
                }
                // Unsuccessful turn (bug hunt 2026-11-05, Bug B):
                // the loop flagged the turn unsuccessful (truthful
                // abort: early_exit / budget_exhausted / max_turns
                // without a synthesized answer). The digest already
                // records `success: false`, but the outcome itself
                // dropped the flag — cron recorded such a routine
                // turn as Ok/done (fake success). Stamp the stop
                // reason so ticket-born callers record the truth.
                if !turn.success {
                    errors.insert(
                        "unsuccessful".to_string(),
                        serde_json::Value::String(turn.stop_reason.clone()),
                    );
                }
                Ok(sstate::TurnResult {
                    reply: turn.final_answer,
                    strategy: "react".to_string(),
                    errors,
                })
            }
            Err(e) => Err(match e {
                htypes::AgentError::Llm(le) => sstate::TurnError::FailedWithLlm {
                    msg: format!("LLM call failed: {le}"),
                    err: le,
                },
                other => sstate::TurnError::Failed(other.to_string()),
            }),
        }
    }
}

impl sstate::Harness for WiredHarness {
    /// Dynamic: the factory re-reads the provider config (file, env, or
    /// wherever the app layer keeps it) on every turn, so a provider
    /// saved after startup flips this to `true` without a restart.
    /// `false` when no provider is configured or the saved config cannot
    /// build a client — the route answers 503 before taking the turn lock.
    fn is_configured(&self) -> bool {
        (self.make_client)().is_ok()
    }

    fn model_name(&self) -> Option<String> {
        // Report the model turns will actually use: the factory re-reads
        // the provider config on every call, so a model saved after
        // startup is what counts (mirrors `resolve_turn_model`). The
        // startup snapshot and the client's static default are only
        // fallbacks. `None` (→ "unconfigured") when no provider is
        // configured at all.
        if let Ok(active) = (self.make_client)() {
            if !active.model.trim().is_empty() {
                return Some(active.model.clone());
            }
            if !self.model.is_empty() {
                return Some(self.model.clone());
            }
            let d = active.client.default_model().to_string();
            if !d.is_empty() {
                return Some(d);
            }
        }
        if !self.model.is_empty() {
            return Some(self.model.clone());
        }
        None
    }

    fn run_turn(&self, req: sstate::TurnRequest) -> sstate::BoxFuture<'_, Result<sstate::TurnResult, sstate::TurnError>> {
        Box::pin(async move {
            // Every turn runs inside a plan context so the update_plan
            // tool knows which session its plan belongs to and where
            // to stream it.
            let ctx = crate::tools::plan::PlanContext {
                session_id: req.session_id.clone(),
                progress: req.progress.clone(),
            };
            // The deep_research tool plans and digests with the turn's
            // own provider/model: hand it a factory that rebuilds that
            // client on demand (same task-local pattern as the plan
            // context), honoring this turn's per-bot override.
            let research_factory = research_llm_factory(self, &req);
            let turn = crate::tools::plan::PLAN_CONTEXT.scope(ctx, self.run_react_turn(req));
            crate::tools::research::RESEARCH_LLM
                .scope(research_factory, turn)
                .await
        })
    }
}

/// Build the `deep_research` tool's LLM factory for one turn. The
/// closure rebuilds the turn's client with the same resolution rules
/// as `run_react_turn` — per-bot override wins, the saved model wins
/// over the startup snapshot — so research runs on the user's real
/// provider, never on a stale or default one.
fn research_llm_factory(
    harness: &WiredHarness,
    req: &sstate::TurnRequest,
) -> Arc<crate::tools::research::ResearchLlmFactory> {
    let make_client = harness.make_client.clone();
    let make_client_for = harness.make_client_for.clone();
    let startup_model = harness.model.clone();
    let ov = req.provider_override.clone();
    Arc::new(move || {
        let active = match (&ov, &make_client_for) {
            (Some(o), Some(factory)) => factory(&o.provider_id, o.model.as_deref()).ok()?,
            _ => (make_client)().ok()?,
        };
        let model = resolve_turn_model(
            ov.is_some(),
            &active.model,
            &startup_model,
            active.client.default_model(),
        );
        let adapter = ProviderLlmAdapter::new(active.client, model).with_effort(active.effort);
        Some(Arc::new(adapter) as Arc<dyn htypes::LlmClient>)
    })
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Decide which model a turn runs with. `active_model` comes from the
/// per-turn factory (fresh provider config); `startup_model` is the
/// snapshot taken when the harness was built and must NOT shadow a
/// model the user saved later — that shadowing was a live bug: after
/// switching provider/model in Settings, turns kept sending the
/// startup model to the new provider (e.g. gpt-5.5 to Antigravity →
/// HTTP 404) until the app restarted.
fn resolve_turn_model(
    has_override: bool,
    active_model: &str,
    startup_model: &str,
    client_default: &str,
) -> String {
    if has_override {
        if active_model.trim().is_empty() {
            client_default.to_string()
        } else {
            active_model.to_string()
        }
    } else if !active_model.trim().is_empty() {
        active_model.to_string()
    } else if startup_model.is_empty() {
        client_default.to_string()
    } else {
        startup_model.to_string()
    }
}

/// Heuristic: is this a simple conversational message that doesn't need
/// tools? Conservative — false negatives just take the slow ReAct path.
/// False positives would skip tools the user needed, so task indicators
/// always force the full loop.
fn is_chitchat(prompt: &str) -> bool {
    // The prompt is wrapped ("{history}{from} says:\n\n{text}\n\n..."),
    // so extract the user's actual text for classification.
    let text = extract_user_text(prompt);
    let t = text.trim();
    if t.is_empty() {
        return false;
    }
    // Too long → probably a real task.
    if t.chars().count() > 180 {
        return false;
    }
    let lower = t.to_lowercase();
    // Task/code indicators → full ReAct loop.
    const TASK_MARKERS: &[&str] = &[
        "```", "http://", "https://", ".rs", ".py", ".js", ".ts", ".tsx",
        ".json", ".md", ".txt", "file", "code", "lỗi", "loi", "bug",
        "sửa", "sua", "viết", "viet", "tạo", "tao", "xóa", "xoa",
        "đọc", "doc", "mở", "mo", "tìm", "tim", "chạy", "chay",
        "run", "install", "cài", "cai", "deploy", "git", "docker",
        "test", "debug", "fix", "tool", "skill", "mcp", "chart", "biểu đồ", "bieu do",
    ];
    for marker in TASK_MARKERS {
        if lower.contains(marker) {
            return false;
        }
    }
    // Imperative action / purchase requests ("đặt cho anh một phần
    // cơm gà… trên ShopeeFood") are work for the agent loop, never
    // chitchat: the fast path has no tools, so it could only decline
    // a request the product can actually attempt with the browser.
    if has_action_request(&lower) {
        return false;
    }
    // Local / proximity requests ("có quán phở nào gần nhất không?")
    // are work for the agent loop too — even without a "tìm" verb:
    // answering "nearest" needs the stored user location plus live
    // place data, neither of which the tool-less fast path has.
    if has_local_intent(&lower) {
        return false;
    }
    // Slash commands are handled by the frontend; if one slips through,
    // don't fast-path it.
    if t.starts_with('/') {
        return false;
    }
    true
}

/// Does this (already lowercased) message ask the bot to DO a
/// purchase / booking-style action, as opposed to asking a question
/// ABOUT one? Matched on whole words and fixed phrases, NOT raw
/// substrings — substring matching misfires on exactly the words
/// around this domain: "facebook" contains "book", "một" is not
/// "mua", "mưa" (rain) is not "mua" (buy). Whole-word matching on
/// the precomposed forms users actually type (plus the unaccented
/// twins, for users typing without diacritics) keeps short factual
/// questions ("cơm gà bao nhiêu calo", "một phần cơm gà giá bao
/// nhiêu") on the fast path while imperatives ("đặt…", "mua hộ…",
/// "order me…", "book…") escalate to the agent loop.
pub(crate) fn has_action_request(lower: &str) -> bool {
    // Fixed multi-word imperatives first (they contain the single
    // verbs too, but listing them documents the intended shapes).
    const ACTION_PHRASES: &[&str] = &[
        "đặt hộ", "dat ho", "mua hộ", "mua ho", "đặt hàng", "dat hang",
        "đặt món", "dat mon", "mua sắm", "mua sam", "order me",
        "buy me", "book me",
        // Plan / deliverable requests (group-chat failure 2026-11-03:
        // "@Coder lên plan triển khai phần mềm kế toán cho anh" was
        // answered as small talk because no marker fired). The plan
        // NOUNS alone ("kế hoạch", "plan") are deliberately NOT
        // markers — opinions and small talk use them too ("mọi người
        // thấy kế hoạch này thế nào", "cuối tuần này có plan gì
        // không"); only the imperative verb+noun shapes are.
        "lên plan", "len plan", "lên kế hoạch", "len ke hoach",
        "make a plan", "create a plan", "draft a plan",
        // Delegation imperatives: asking a bot to go discuss/work
        // with a teammate is a work order, not conversation.
        "trao đổi với", "trao doi voi", "discuss with",
        // English deliverable imperatives ("write me a summary").
        // The "me a/the" tail keeps reports and the noun "write-up"
        // out; the Vietnamese "viết/soạn cho …" shapes need verb
        // position, so they are checked structurally below instead.
        "write me a", "write me the", "draft me a", "draft me the",
    ];
    if ACTION_PHRASES.iter().any(|p| lower.contains(p)) {
        return true;
    }
    const ACTION_WORDS: &[&str] = &[
        "đặt", "dat", "mua", "order", "orders", "buy", "buys", "book",
        "books", "booking", "thuê", "thue",
        // Whole words only, on purpose: "deployment" /
        // "implementation" are nouns and must stay social
        // ("the deployment plan looks good").
        "deploy", "deploys", "deploying", "implement", "implements",
        "implementing",
    ];
    let words = content_words(lower);
    if words.iter().any(|word| ACTION_WORDS.contains(word)) {
        return true;
    }
    // "triển khai" is NOT a bare phrase marker: it is a verb in
    // "triển khai hệ thống mới đi" but a noun modifier in "kế hoạch
    // triển khai" ("deployment plan") — the bare substring forced
    // the opinion question "mọi người thấy kế hoạch triển khai này
    // thế nào" into a working turn (Phase 3 review, battery C2).
    // It only counts in imperative position; see
    // [`has_imperative_trienkhai`].
    if has_imperative_trienkhai(&words) {
        return true;
    }
    // Imperative deliverables "viết/soạn cho anh/em …" — same verb-
    // position discipline; see [`has_deliverable_request`].
    has_deliverable_request(&words)
}

/// Content words of an already-lowercased message: split on
/// non-alphanumerics (the same tokenisation the whole-word checks
/// above use), with `@mention` chunks dropped — a mention names the
/// addressee, it is not part of the sentence's word order.
fn content_words(lower: &str) -> Vec<&str> {
    let mut words = Vec::new();
    for chunk in lower.split_whitespace() {
        if chunk.starts_with('@') {
            continue;
        }
        words.extend(
            chunk
                .split(|c: char| !c.is_alphanumeric())
                .filter(|w| !w.is_empty()),
        );
    }
    words
}

/// Words that may precede an imperative verb without breaking its
/// verb position: subject pronouns ("em triển khai …"), request
/// helpers ("nhờ em …", "hãy …", "giúp anh …") and verb-chain heads
/// ("bắt đầu / tiếp tục / thực hiện triển khai …"). Anything else
/// in front — a perception verb ("thấy"), a noun-phrase head
/// ("kế hoạch", "bản"), another subject ("mọi người") — means the
/// verb-shaped word is part of a statement or a noun phrase, not
/// an order to the bot.
const IMPERATIVE_PRECEDERS: &[&str] = &[
    "em", "anh", "chị", "chi", "bạn", "ban", "mình", "minh", "tôi", "toi",
    "chúng", "chung", "ta", "hãy", "hay", "cứ", "cu", "nhờ", "nho",
    "giúp", "giup", "hộ", "ho", "xin", "vui", "lòng", "long",
    "bắt", "bat", "đầu", "dau", "tiếp", "tiep", "tục", "tuc",
    "thực", "thuc", "hiện", "hien",
];

/// Is "triển khai" used here as an imperative VERB? True only when
/// some occurrence stands in verb position — every content word
/// before it is an [`IMPERATIVE_PRECEDERS`] word (or there are
/// none) — and is not immediately followed by a demonstrative /
/// possessive ("này", "đó", "của"…): "(kế hoạch/bản) triển khai
/// này/của…" is a noun phrase ("this deployment plan / the
/// partner's deployment"), never an order. The owner's string
/// still fires via "lên plan" / "lên kế hoạch" above; this check
/// covers the bare verb shapes ("triển khai hệ thống mới cho anh
/// đi", "em triển khai bản này lên server đi").
fn has_imperative_trienkhai(words: &[&str]) -> bool {
    const NOUN_TAIL: &[&str] = &[
        "này", "nay", "đó", "do", "ấy", "ay", "của", "cua", "kia",
    ];
    for i in 0..words.len() {
        if (words[i] == "triển" || words[i] == "trien")
            && words.get(i + 1) == Some(&"khai")
        {
            if let Some(next) = words.get(i + 2) {
                if NOUN_TAIL.contains(next) {
                    continue;
                }
            }
            if words[..i]
                .iter()
                .all(|w| IMPERATIVE_PRECEDERS.contains(w))
            {
                return true;
            }
        }
    }
    false
}

/// Is this an imperative deliverable request "viết/soạn cho
/// <pronoun> …" ("viết cho anh dàn ý …", "em soạn cho anh …")?
/// The verb must stand in verb position (same discipline as
/// [`has_imperative_trienkhai`]): in "bài viết cho anh tuấn này
/// hay" the "viết" belongs to the noun "bài viết" ("the article")
/// and the message is praise, not an order; in "anh viết dàn ý
/// hay quá" there is no "cho" tail at all.
fn has_deliverable_request(words: &[&str]) -> bool {
    const VERBS: &[&str] = &["viết", "viet", "soạn", "soan"];
    const RECIPIENTS: &[&str] = &[
        "anh", "em", "chị", "chi", "mình", "minh", "tôi", "toi", "bạn", "ban",
    ];
    for i in 0..words.len() {
        if VERBS.contains(&words[i])
            && words.get(i + 1) == Some(&"cho")
            && words.get(i + 2).is_some_and(|w| RECIPIENTS.contains(w))
            && words[..i]
                .iter()
                .all(|w| IMPERATIVE_PRECEDERS.contains(w))
        {
            return true;
        }
    }
    false
}

/// Does this (already lowercased) message carry LOCAL / proximity
/// intent — the user wants something NEAR a place ("tìm quán cơm gà
/// gần nhất", "any cafés near me?")? Same matching discipline as
/// [`has_action_request`]: fixed multi-word phrases plus whole-word
/// single markers, with unaccented Vietnamese twins.
///
/// Deliberately EXCLUDED: "gần đây" — in Vietnamese that phrase is
/// temporal ("recently"), not spatial ("gần đây trời nóng quá" is
/// small talk about the weather lately, not a place search). Note
/// "ở gần đây" ("near here") still matches via "ở gần", as it should.
fn has_local_intent(lower: &str) -> bool {
    const LOCAL_PHRASES: &[&str] = &[
        "gần nhất", "gan nhat", "ở gần", "o gan", "quanh đây", "quanh day",
        "gần nhà", "gan nha", "gần tôi", "gan toi", "near me",
    ];
    if LOCAL_PHRASES.iter().any(|p| lower.contains(p)) {
        return true;
    }
    const LOCAL_WORDS: &[&str] = &["nearby", "nearest", "closest"];
    lower
        .split(|c: char| !c.is_alphanumeric())
        .any(|word| LOCAL_WORDS.contains(&word))
}

/// Second line of defense inside the fast path: never fabricate
/// current facts when answering without tools.
const CHITCHAT_HONESTY_RULE: &str = "You are answering WITHOUT tools or live internet access in this turn — use supplied local excerpts when relevant, otherwise mark unsupported facts unverified. NEVER invent current facts: today's news or rankings, prices, scores, weather, release dates, or who currently holds a role. If the question needs live data or verification, say plainly — in the user's language — that you cannot check it in this quick reply, and offer that a full agent turn can check it with tools. Only state facts you are confident are stable and timeless.";

/// Evidence discipline for agent turns. Live probing (2026-10-21)
/// showed the failure this fixes: the model searched, got snippets
/// containing the actual gold price WITH a date, then fetched the
/// official page — which loads prices dynamically and yielded
/// nothing — and gave up entirely ("check the websites yourself"),
/// ignoring the evidence already in hand. Nothing in the turn told
/// it snippets are citable evidence or that current facts need a
/// source and a date.
const SEARCH_GROUNDING_RULE: &str = "EVIDENCE RULES for questions about current or external facts (prices, news, weather, rankings, releases, statistics):\n- Your evidence is what your tools returned in THIS turn — never fill gaps in current facts from memory.\n- Search-result snippets are evidence too, but only leads: open the source before citing or plotting a value. Label snippet-only claims unverified.\n- Give the best concrete figure/fact you found, and cite where it comes from: source name + URL, plus the date the SOURCE reports when it shows one. If the newest figure you found is not from today, say so plainly.\n- When sources disagree, prefer the most recent one and mention the disagreement in one line.\n- Stop searching once the evidence answers the question: usually 1–2 searches and 1–2 page fetches are enough. Do not keep re-searching the same fact with reworded queries.\n- DISTANCES: a distance or travel-time figure may be stated as fact ONLY when a tool returned it in this turn (the maps skill's distance_m, place coordinates, Google Maps page content) or when you computed it from tool-obtained coordinates of BOTH ends — and then say it is straight-line (\"đường chim bay\"). Otherwise present the address and label the figure an estimate (\"ước lượng\") or omit it. Never rank places as 'nearest' on unstated estimates without disclosing that they are estimates.";

/// The two research gears. Which one applies to THIS turn is decided by
/// the router (classify_research_depth) and stated in a ROUTING DECISION
/// line — the model does not get to pick its own gear, because left to
/// itself it either never researches deeply or researches everything.
const RESEARCH_RULE: &str = "RESEARCH TOOLS: web_search / web_fetch answer quick single facts; deep_research runs a full multi-source research pipeline (slow, thorough). The ROUTING DECISION line below states which gear THIS turn is in — follow it exactly.";

/// How much research a turn is allowed to do, decided per question by
/// [`classify_research_depth`] before the model runs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum ResearchDepth {
    /// One fact, one or two lookups. `deep_research` is gated OFF.
    Quick,
    /// Broad / multi-part / comparison research. `deep_research` is
    /// available and the routing line tells the model to use it first.
    Deep,
}

/// Classify a question's research depth from its wording. Deterministic
/// and conservative: a single strong signal is rarely enough — explicit
/// research intent scores 3 (deep on its own), comparison 2, breadth 1,
/// multi-part structure (2+ question marks) 2, length 1–2; deep needs
/// a total of 3+. One-fact questions ("giá vàng hôm nay bao nhiêu")
/// score 0 and stay quick.
///
/// The marker lists are multilingual (vi, en, zh, ja, ko, fr, de, es,
/// pt, ru, th, id/ms): Dias is a worldwide product, so a French or
/// Japanese research request must route exactly like a Vietnamese one.
/// Markers are stems/distinctive phrases chosen to avoid cross-language
/// false positives; the language-neutral signals (question marks,
/// length) apply to every language.
pub(crate) fn classify_research_depth(prompt: &str) -> ResearchDepth {
    let text = extract_user_text(prompt);
    let lower = text.to_lowercase();
    let mut score: i32 = 0;

    const EXPLICIT: &[&str] = &[
        "nghiên cứu", "nghien cuu", "research", "deep dive", "deep research",
        "phân tích sâu", "phan tich sau", "phân tích chi tiết", "phan tich chi tiet",
        "tổng quan", "tong quan", "báo cáo", "bao cao", "survey", "khảo sát", "khao sat",
        "tìm hiểu sâu", "tim hieu sau", "tìm hiểu kỹ", "tim hieu ky",
        "đánh giá toàn diện", "danh gia toan dien",
        // zh / ja / ko
        "研究", "调查", "深入分析", "综述", "调研",
        "調査", "深掘り", "包括的な",
        "연구", "심층", "조사",
        // fr / de / es / pt
        "recherche approfondie", "analyse détaillée", "étude approfondie",
        "recherchier", "tiefgehende recherche", "detaillierte analyse", "studie",
        "untersuchung",
        "investigación", "investiga", "análisis detallado", "estudio en profundidad",
        "pesquisa aprofundada", "pesquis", "análise detalhada",
        // ru / th / id-ms
        "исслед", "глубокий анализ", "детальный обзор",
        "วิจัย", "ศึกษาเชิงลึก",
        "penelitian", "riset mendalam", "kajian mendalam", "teliti",
    ];
    if EXPLICIT.iter().any(|m| lower.contains(m)) {
        score += 3;
    }
    const COMPARE: &[&str] = &[
        "so sánh", "so sanh", "compare", "comparison", " versus ", " vs ",
        "khác nhau", "khac nhau", "khác gì", "khac gi", "nên chọn", "nen chon",
        "tốt hơn", "tot hon", "ưu nhược", "uu nhuoc", "pros and cons",
        "khác biệt", "khac biet",
        // zh / ja / ko
        "比较", "对比", "区别", "哪个好", "优缺点",
        "比較", "違い", "どちらが", "メリットとデメリット",
        "비교", "차이점", "장단점", "어떤 것이 더",
        // fr / de / es / pt ("compara" is the shared fr/es/pt stem)
        "comparer", "compara", "différence", "lequel est meilleur",
        "avantages et inconvénients",
        "vergleich", "unterschied", "besser als", "vor- und nachteile",
        "diferencia", "cuál es mejor", "pros y contras",
        "diferença", "qual é melhor", "prós e contras",
        // ru / th / id-ms
        "сравн", "разница", "что лучше", "чем отличается", "плюсы и минусы",
        "เปรียบเทียบ", "ต่างกันอย่างไร", "ข้อดีข้อเสีย",
        "banding", "perbedaan", "mana yang lebih baik",
        "kelebihan dan kekurangan",
    ];
    if COMPARE.iter().any(|m| lower.contains(m)) {
        score += 2;
    }
    const BREADTH: &[&str] = &[
        "các loại", "cac loai", "những cách", "nhung cach", "liệt kê", "liet ke",
        "danh sách", "danh sach", "xếp hạng", "xep hang", "xu hướng", "xu huong",
        "toàn cảnh", "toan canh", "trên thị trường", "tren thi truong",
        "những yếu tố", "nhung yeu to", "các yếu tố", "cac yeu to",
        // zh / ja / ko
        "各种类型", "类型有哪些", "列表", "排名", "趋势", "因素",
        "種類", "一覧", "ランキング", "トレンド", "要因",
        "종류", "목록", "순위", "트렌드", "요인",
        // fr / de / es / pt
        "types de", "liste des", "classement", "tendances", "facteurs",
        "arten von", "liste der", "trends", "faktoren",
        "tipos de", "lista de", "tendencias", "factores",
        "tendências", "fatores",
        // ru / th / id-ms
        "виды", "список", "рейтинг", "тренды", "факторы",
        "ประเภท", "รายการ", "อันดับ", "แนวโน้ม", "ปัจจัย",
        "jenis", "daftar", "peringkat", "tren pasar", "faktor",
    ];
    if BREADTH.iter().any(|m| lower.contains(m)) {
        score += 1;
    }
    if text.matches('?').count() >= 2 {
        score += 2;
    }
    let chars = text.chars().count();
    if chars > 280 {
        score += 1;
    }
    if chars > 600 {
        score += 1;
    }
    if score >= 3 {
        ResearchDepth::Deep
    } else {
        ResearchDepth::Quick
    }
}

/// Apply the routing decision to a turn's tool filter: on a Quick turn,
/// `deep_research` is denied — unless the bot has an explicit allowlist
/// (a human configured exactly those tools; their config wins and the
/// executor gate is skipped too).
pub(crate) fn gate_research_tools(
    filter: &sstate::BotTools,
    depth: ResearchDepth,
) -> sstate::BotTools {
    match (filter, depth) {
        (_, ResearchDepth::Deep) => filter.clone(),
        (sstate::BotTools::Allow(_), ResearchDepth::Quick) => filter.clone(),
        (sstate::BotTools::All, ResearchDepth::Quick) => {
            sstate::BotTools::DenyOnly(vec!["deep_research".to_string()])
        }
        (sstate::BotTools::DenyOnly(list), ResearchDepth::Quick) => {
            if list.iter().any(|t| t == "deep_research") {
                filter.clone()
            } else {
                let mut list = list.clone();
                list.push("deep_research".to_string());
                sstate::BotTools::DenyOnly(list)
            }
        }
    }
}

/// A fixed, scoped panel bypasses the full catalog index and session discoveries.
fn skydive_schemas(
    registry: &tools::ToolRegistry,
    filter: &sstate::BotTools,
    teach: bool,
) -> Vec<htypes::ToolSchema> {
    const PANEL: &[&str] = &[
        "desktop_ui_tree", "desktop_windows", "desktop_click_element",
        "desktop_type", "desktop_drag", "desktop_clipboard",
    ];
    let names = if teach { &PANEL[..2] } else { PANEL };
    schemas_for_names(registry, filter, names.iter().map(|s| s.to_string()))
}

fn turn_seed_names(discovered: Vec<String>, computer_signal: bool) -> Vec<String> {
    if !computer_signal {
        return discovered;
    }
    let mut names = discovered;
    for name in crate::tools::browser::BROWSER_TOOL_NAMES {
        if !names.iter().any(|n| n == name) {
            names.push(name.to_string());
        }
    }
    names
}

/// Layer the live computer addendum onto a turn's system prompt.
///
/// Gated twice so non-browser turns pay nothing: no bot id (the
/// user's main chat has no per-bot computer) or a tool shape that
/// clearly leaves the bot no browser tool → prompt untouched. The
/// probe itself never spawns the sidecar
/// ([`crate::tools::browser::BrowserManager::live_computer_addendum`]):
/// a dead sidecar means "computer off" at zero cost, and a failed
/// or unparseable status means NO addendum — unknown state is
/// never invented.
async fn enrich_with_computer_state(req: &mut sstate::TurnRequest) -> bool {
    let Some(bot_id) = req.bot_id.as_deref().filter(|s| !s.trim().is_empty()) else {
        return false;
    };
    if !crate::tools::browser::bot_tools_allow_any_browser(&req.tools) {
        return false;
    }
    let computer_signal = true;
    let Some(addendum) = crate::tools::browser::manager()
        .live_computer_addendum(bot_id)
        .await
    else {
        return computer_signal;
    };
    req.system_prompt = Some(match req.system_prompt.take() {
        Some(base) if !base.trim().is_empty() => format!("{base}\n\n{addendum}"),
        _ => addendum,
    });
    // WS-A turn-start pre-warm: while the model thinks, launch this
    // bot's browser context (warm tier) so a browser call later in
    // the turn skips the Chromium launch. Fire-and-forget and
    // self-gating (never spawns the sidecar, only bots with a saved
    // profile, idle-reaped as usual) — see
    // `BrowserManager::warm_up`. Runs AFTER the addendum above was
    // composed, so the prompt's "right now" line stays truthful
    // about the state at turn start.
    let warm_bot_id = bot_id.to_string();
    tokio::spawn(async move {
        crate::tools::browser::manager().warm_up(&warm_bot_id).await;
    });
    computer_signal
}

/// The system prompt for a ReAct (agent) turn: the caller's prompt
/// plus the evidence rules, which govern any turn that may search.
fn react_system_prompt(req: &sstate::TurnRequest) -> Option<String> {
    // Local-search turns get their own gear, ahead of Quick/Deep: the
    // Quick line ("say what is missing instead of escalating") would
    // strangle a nearest-place search that legitimately needs the
    // maps skill / browser / several lookups, and Deep's research
    // pipeline is the wrong tool for it entirely.
    let routing = if has_local_intent(&extract_user_text(&req.prompt).to_lowercase()) {
        "ROUTING DECISION for this turn: LOCAL SEARCH. Follow the local-search skill (view_skill \"local-search\"): anchor on the stored user location; if none is stored, call get_current_location BEFORE asking the user (it checks the automatic sources on the user's own machine); use the anchor named in the request when one is given, use keyless sources (maps skill, your own browser on Google Maps, web_search), and state a distance only when a tool returned it — otherwise label it an estimate. Do not use deep_research for this."
    } else {
        match classify_research_depth(&req.prompt) {
            ResearchDepth::Deep => "ROUTING DECISION for this turn: DEEP RESEARCH. Call deep_research FIRST with the user's full question (depth \"deep\" when they asked for depth or the topic is contested, otherwise \"standard\"), then answer from its evidence pack and cite its sources. Do not chain many web_search calls instead.",
            ResearchDepth::Quick => "ROUTING DECISION for this turn: QUICK LOOKUP. deep_research is disabled this turn — answer with at most 1-2 web_search / web_fetch calls. If those results genuinely cannot answer, say what is missing instead of escalating on your own.",
        }
    };
    match &req.system_prompt {
        Some(base) if !base.trim().is_empty() => {
            Some(format!("{base}\n\n{SEARCH_GROUNDING_RULE}\n\n{RESEARCH_RULE}\n{routing}"))
        }
        _ => Some(format!("{SEARCH_GROUNDING_RULE}\n\n{RESEARCH_RULE}\n{routing}")),
    }
}

/// Does this message need LIVE external data (today's rankings, news,
/// prices, weather, a page behind a URL)? The chitchat fast path has
/// no tools, so these must escalate to the full agent loop even when
/// the composer mode is "chat". Deliberately conservative the other
/// way: a time word alone ("hôm nay tôi buồn") does NOT escalate — it
/// also needs an information-seeking signal.
fn needs_live_data(prompt: &str) -> bool {
    let text = extract_user_text(prompt);
    let lower = text.to_lowercase();
    if lower.contains("http://") || lower.contains("https://") {
        return true;
    }
    // Local / proximity intent ("tìm quán … gần nhất") needs live
    // place data by definition — it must reach the agent loop with
    // live-data handling, never the tool-less chitchat fast path.
    if has_local_intent(&lower) {
        return true;
    }
    const STRONG: &[&str] = &[
        "trending", "tin tức", "tin tuc", "thời tiết", "thoi tiet", "weather",
        "tỷ giá", "ty gia", "giá vàng", "gia vang", "giá bitcoin", "gia btc",
        "xổ số", "xo so", "kết quả bóng đá", "ket qua bong da", "tỉ số", "ti so",
        "tra cứu", "tra cuu", "tra trên mạng", "tìm trên mạng", "tim tren mang",
        "search the web", "look up", "hot nhất", "hot nhat",
        // zh / ja / ko: weather, news, gold price, exchange rate, hot search
        "天气", "新闻", "金价", "汇率", "热搜",
        "天気", "ニュース", "為替レート", "金価格",
        "날씨", "뉴스", "환율", "금 가격",
        // fr / de / es / pt
        "météo", "quel temps", "actualités", "prix de l'or",
        "wetter", "nachrichten", "goldpreis", "wechselkurs",
        "qué tiempo", "noticias", "precio del oro",
        "notícias", "preço do ouro", "câmbio",
        // ru / th / id
        "погода", "новости", "цена золота", "курс валют",
        "อากาศ", "ข่าว", "ราคาทอง",
        "cuaca", "berita", "harga emas",
    ];
    if STRONG.iter().any(|m| lower.contains(m)) {
        return true;
    }
    const TIME: &[&str] = &[
        "hôm nay", "hom nay", "hiện tại", "hien tai", "hiện nay", "hien nay",
        "mới nhất", "moi nhat", "tuần này", "tuan nay", "tháng này", "thang nay",
        "năm nay", "nam nay", "bây giờ", "bay gio", "vừa mới", "vua moi",
        "gần đây", "gan day", "today", "currently", "right now", "latest",
        "this week", "this month",
        // zh / ja (最新/最近 shared) / ko
        "今天", "现在", "最新", "本周", "本月", "今年", "最近",
        "今日", "今週", "今月",
        "오늘", "지금", "최신", "이번 주", "이번 달", "최근",
        // fr / de / es / pt
        "aujourd'hui", "actuellement", "en ce moment", "cette semaine",
        "ce mois", "récemment", "dernières",
        "heute", "aktuell", "diese woche", "diesen monat", "neuesten",
        "hoy", "actualmente", "ahora mismo", "esta semana", "este mes",
        "recientemente", "últimas",
        "hoje", "atualmente", "esta semana", "este mês", "recentemente",
        // ru / th / id
        "сегодня", "сейчас", "последние", "на этой неделе", "в этом месяце",
        "недавно",
        "วันนี้", "ตอนนี้", "ล่าสุด", "สัปดาห์นี้", "เดือนนี้",
        "hari ini", "sekarang", "terbaru", "minggu ini", "bulan ini",
    ];
    const SEEK: &[&str] = &[
        "hot", "nổi bật", "noi bat", "tìm", "tim", "giá", "gia", "repo",
        "top", "xếp hạng", "xep hang", "tình hình", "tinh hinh", "diễn biến",
        "dien bien", "có gì", "co gi", "sự kiện", "su kien", "best", "popular",
        "find", "show me", "what's", "what is",
        // zh / ja / ko
        "找", "查一下", "价格", "最受欢迎", "排名", "情况",
        "探して", "調べて", "価格", "人気", "ランキング", "状況",
        "찾아", "가격", "인기", "순위", "상황",
        // fr / de / es / pt
        "cherche", "trouve", "prix", "meilleur", "populaires", "classement",
        "situation",
        "suche", "finde", "preis", "beste", "beliebtesten", "ranking",
        "busca", "encuentra", "precio", "mejor", "populares", "situación",
        "cuál es",
        "procure", "encontre", "preço", "melhor", "situação", "qual é",
        // ru / th / id
        "найди", "ищи", "цена", "лучший", "популярные", "рейтинг", "ситуация",
        "ค้นหา", "ราคา", "ดีที่สุด", "ยอดนิยม", "อันดับ", "สถานการณ์",
        "cari", "temukan", "harga", "terbaik", "populer", "peringkat",
        "situasi",
    ];
    TIME.iter().any(|m| lower.contains(m)) && SEEK.iter().any(|m| lower.contains(m))
}

/// Extract the user's raw text from the wrapped prompt format
/// `"{history}{from_name} says:\n\n{text}\n\nReply as yourself..."`.
fn extract_user_text(prompt: &str) -> &str {
    if let Some(says_pos) = prompt.find(" says:\n\n") {
        let after = &prompt[says_pos + " says:\n\n".len()..];
        if let Some(reply_pos) = after.find("\n\nReply as yourself") {
            return after[..reply_pos].trim();
        }
        return after.trim();
    }
    prompt.trim()
}


#[cfg(test)]
#[path = "wiring_tests.rs"]
mod tests;
