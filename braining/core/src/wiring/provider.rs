use super::*;

/// Map a harness message onto the provider wire format.
///
/// The harness stores roles as plain strings (`"system"`, `"user"`,
/// `"assistant"`, `"tool"`). Unknown strings degrade to `user` rather than
/// failing the whole turn — the model still sees the content.
pub(super) fn to_provider_message(m: &htypes::Message) -> providers::Message {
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

/// Decide which model a turn runs with. `active_model` comes from the
/// per-turn factory (fresh provider config); `startup_model` is the
/// snapshot taken when the harness was built and must NOT shadow a
/// model the user saved later — that shadowing was a live bug: after
/// switching provider/model in Settings, turns kept sending the
/// startup model to the new provider (e.g. gpt-5.5 to Antigravity →
/// HTTP 404) until the app restarted.
pub(super) fn resolve_turn_model(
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
