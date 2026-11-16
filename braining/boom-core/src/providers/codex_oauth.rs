//! Codex OAuth provider (ChatGPT Plus/Pro subscription via OAuth).
//!
//! Uses OpenAI's Responses API at `chatgpt.com/backend-api/codex/responses`
//! with an OAuth bearer token. The token comes from the Codex CLI OAuth flow.
//!
//! OAuth config learned from 9Router (MIT); rewritten for Boom.

use std::time::Duration;

use serde_json::{json, Value};

use super::{
    drive_stream,
    oauth::{self, OAuthConfig},
    ChatRequest, ChatResponse, EventStream, LlmClient, Message, ProviderError, Role, SseEvent,
    StreamAccumulator, ToolCall, Usage,
};

/// OAuth config for Codex (public values from 9Router).
pub static CODEX_OAUTH_CONFIG: OAuthConfig = OAuthConfig {
    provider_id: "codex-oauth",
    client_id: "app_EMoamEEZ73f0CkXaXp7hrann",
    client_secret: None,
    authorize_url: "https://auth.openai.com/oauth/authorize",
    token_url: "https://auth.openai.com/oauth/token",
    scopes: &["openid", "profile", "email", "offline_access"],
    pkce: true,
    extra_params: &[
        ("id_token_add_organizations", "true"),
        ("codex_cli_simplified_flow", "true"),
        ("originator", "codex_cli_rs"),
    ],
    // OpenAI registered exactly this redirect for the Codex CLI client;
    // the authorize endpoint rejects any other redirect_uri outright.
    fixed_redirect_uri: Some("http://127.0.0.1:1455/auth/callback"),
    fetch_userinfo_email: false,
};

const API_URL: &str = "https://chatgpt.com/backend-api/codex/responses";

/// Codex via OAuth subscription.
pub struct CodexOAuthClient {
    model: String,
    http: reqwest::Client,
}

impl CodexOAuthClient {
    pub fn new(model: String, timeout: Duration) -> Result<Self, ProviderError> {
        let http = reqwest::Client::builder()
            .timeout(timeout)
            .build()
            .map_err(ProviderError::from_reqwest)?;
        Ok(Self { model, http })
    }

    fn model_id(&self, req: &ChatRequest) -> String {
        if req.model.trim().is_empty() {
            if self.model.trim().is_empty() {
                "gpt-5.5".to_string()
            } else {
                self.model.clone()
            }
        } else {
            req.model.clone()
        }
    }

    /// Boom messages → Responses API `input[]`.
    ///
    /// Tool history round-trips in the Responses-native shapes (H6):
    /// an assistant message's tool calls become `function_call` input
    /// items and a [`Role::Tool`] message becomes a
    /// `function_call_output` item keyed by its `tool_call_id` —
    /// flattening either into user text (the old behaviour) made tool
    /// history unintelligible to the API.
    fn to_input(messages: &[Message]) -> Vec<Value> {
        let mut out: Vec<Value> = Vec::new();
        for m in messages {
            if m.role == Role::Tool {
                out.push(json!({
                    "type": "function_call_output",
                    "call_id": m.tool_call_id.clone().unwrap_or_default(),
                    "output": m.content,
                }));
                continue;
            }
            let role = match m.role {
                Role::System => "system",
                Role::User => "user",
                Role::Assistant => "assistant",
                Role::Tool => unreachable!("handled above"),
            };
            // Emit the message item when it carries text/images, or
            // when it has no tool calls at all (preserves the plain
            // message shape for every non-tool turn).
            if !m.content.is_empty() || !m.images.is_empty() || m.tool_calls.is_empty() {
                let mut content = vec![json!({ "type": "input_text", "text": m.content })];
                // Vision input (Responses API shape).
                for img in &m.images {
                    content.push(json!({
                        "type": "input_image",
                        "image_url": img.data_url(),
                    }));
                }
                out.push(json!({
                    "role": role,
                    "content": content,
                }));
            }
            if m.role == Role::Assistant {
                for tc in &m.tool_calls {
                    out.push(json!({
                        "type": "function_call",
                        "call_id": tc.id,
                        "name": tc.name,
                        // Responses API carries arguments as a JSON
                        // string, not an embedded object.
                        "arguments": tc.arguments.to_string(),
                    }));
                }
            }
        }
        out
    }

    fn build_body(&self, req: &ChatRequest, stream: bool) -> Value {
        let mut body = json!({
            "model": self.model_id(req),
            "input": Self::to_input(&req.messages),
            "stream": stream,
        });
        if let Some(max) = req.max_tokens {
            body["max_output_tokens"] = json!(max);
        }
        // Tool definitions in the Responses-API shape (H6): flat
        // `{"type":"function","name":...}` — NOT the Chat Completions
        // nested `{"function":{...}}` wrapper.
        if let Some(tools) = &req.tools {
            if !tools.is_empty() {
                let mapped: Vec<Value> = tools
                    .iter()
                    .map(|t| {
                        json!({
                            "type": "function",
                            "name": t.name,
                            "description": t.description.clone().unwrap_or_default(),
                            "parameters": t.parameters,
                        })
                    })
                    .collect();
                body["tools"] = Value::Array(mapped);
            }
        }
        body
    }

    fn parse_response(v: &Value) -> (String, Vec<ToolCall>, Option<Usage>) {
        // Responses API: output[] items are `message` (content[] of
        // output_text parts) and `function_call` items (H6) — walk
        // ALL of them, in order.
        let mut text = String::new();
        let mut tool_calls: Vec<ToolCall> = Vec::new();
        if let Some(output) = v.get("output").and_then(Value::as_array) {
            for item in output {
                match item.get("type").and_then(Value::as_str) {
                    Some("message") => {
                        if let Some(parts) = item.get("content").and_then(Value::as_array) {
                            for part in parts {
                                if let Some(t) = part.get("text").and_then(Value::as_str) {
                                    text.push_str(t);
                                } else if let Some(r) = part.get("refusal").and_then(Value::as_str)
                                {
                                    text.push_str(r);
                                }
                            }
                        }
                    }
                    Some("function_call") => {
                        // Arguments arrive as a JSON string; reuse
                        // the shared parser so malformed JSON lands
                        // in `args_error` like every other provider.
                        let (arguments, args_error) =
                            super::openai::parse_tool_arguments(item.get("arguments"));
                        tool_calls.push(ToolCall {
                            id: item
                                .get("call_id")
                                .and_then(Value::as_str)
                                .or_else(|| item.get("id").and_then(Value::as_str))
                                .map(str::to_string)
                                .unwrap_or_else(|| format!("call_{}", tool_calls.len())),
                            name: item
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string(),
                            arguments,
                            args_error,
                            thought_signature: None,
                        });
                    }
                    _ => {}
                }
            }
        }
        let usage = v.get("usage").map(|u| Usage {
            input_tokens: u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0),
            output_tokens: u
                .get("output_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            // The Responses API reports prompt-cache hits under
            // `input_tokens_details.cached_tokens` (a subset of
            // `input_tokens`, same accounting as OpenAI). It used to
            // be dropped here, which made Codex cache hit-rate
            // invisible in the usage ledger.
            cache_read_tokens: u
                .get("input_tokens_details")
                .and_then(|d| d.get("cached_tokens"))
                .and_then(Value::as_u64)
                .unwrap_or(0),
            cache_write_tokens: 0,
            reasoning_tokens: u
                .get("output_tokens_details")
                .and_then(|d| d.get("reasoning_tokens"))
                .and_then(Value::as_u64)
                .unwrap_or(0),
        });
        (text, tool_calls, usage)
    }
}

struct CodexStreamAccum {
    out: Vec<Result<String, ProviderError>>,
    finished: bool,
}

impl CodexStreamAccum {
    fn new() -> Self {
        Self {
            out: Vec::new(),
            finished: false,
        }
    }
}

impl StreamAccumulator for CodexStreamAccum {
    fn feed(&mut self, event: &SseEvent) {
        // Responses API streams `response.output_text.delta` events.
        if event.event == "response.completed" || event.data.trim() == "[DONE]" {
            self.finished = true;
            return;
        }
        let Ok(v) = serde_json::from_str::<Value>(&event.data) else {
            return;
        };
        if v.get("type").and_then(Value::as_str) == Some("response.output_text.delta") {
            if let Some(delta) = v.get("delta").and_then(Value::as_str) {
                if !delta.is_empty() {
                    self.out
                        .push(Ok(json!({ "token": delta }).to_string()));
                }
            }
        }
    }

    fn finish(&mut self) {
        self.finished = true;
        self.out.push(Ok(json!({ "done": true }).to_string()));
    }

    fn pop(&mut self) -> Option<Result<String, ProviderError>> {
        if self.out.is_empty() {
            None
        } else {
            Some(self.out.remove(0))
        }
    }

    fn is_done(&self) -> bool {
        self.finished && self.out.is_empty()
    }

    fn push_transport_error(&mut self, e: ProviderError) {
        self.out.push(Err(e));
        self.finished = true;
    }
}

#[async_trait::async_trait]
impl LlmClient for CodexOAuthClient {
    async fn complete(&self, req: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        let token = oauth::access_token(&CODEX_OAUTH_CONFIG).await?;
        let model = self.model_id(req);
        let resp = self
            .http
            .post(API_URL)
            .bearer_auth(token)
            .header("originator", "codex_cli_rs")
            .header("User-Agent", "codex_cli_rs/0.50.0")
            .json(&self.build_body(req, false))
            .send()
            .await
            .map_err(ProviderError::from_reqwest)?;
        let resp = super::ensure_success(resp, "codex-oauth", &model).await?;
        super::plan_usage::record_codex(resp.headers());
        let v: Value = resp
            .json()
            .await
            .map_err(|e| ProviderError::Parse(format!("bad response: {e}")))?;
        let (text, tool_calls, usage) = Self::parse_response(&v);
        Ok(ChatResponse {
            content: text,
            tool_calls,
            usage,
            ..Default::default()
        })
    }

    async fn stream(&self, req: &ChatRequest) -> Result<EventStream, ProviderError> {
        let token = oauth::access_token(&CODEX_OAUTH_CONFIG).await?;
        let model = self.model_id(req);
        let resp = self
            .http
            .post(API_URL)
            .bearer_auth(token)
            .header("originator", "codex_cli_rs")
            .header("User-Agent", "codex_cli_rs/0.50.0")
            .header("Accept", "text/event-stream")
            .json(&self.build_body(req, true))
            .send()
            .await
            .map_err(ProviderError::from_reqwest)?;
        let resp = super::ensure_success(resp, "codex-oauth", &model).await?;
        super::plan_usage::record_codex(resp.headers());
        Ok(drive_stream(resp, CodexStreamAccum::new()))
    }

    fn provider_id(&self) -> &'static str {
        "codex-oauth"
    }

    fn default_model(&self) -> &str {
        if self.model.trim().is_empty() {
            "gpt-5.5"
        } else {
            &self.model
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::types::ToolSpec;

    fn client() -> CodexOAuthClient {
        CodexOAuthClient::new("gpt-5.5".to_string(), Duration::from_secs(5)).expect("client")
    }

    fn sample_tool() -> ToolSpec {
        ToolSpec {
            name: "web_search".to_string(),
            description: Some("search the web".to_string()),
            parameters: json!({ "type": "object", "properties": { "query": { "type": "string" } } }),
        }
    }

    #[test]
    fn build_body_includes_tools_in_responses_shape() {
        let mut req = ChatRequest::new("gpt-5.5", vec![Message::user("hi")]);
        req.tools = Some(vec![sample_tool()]);
        let body = client().build_body(&req, false);
        let tools = body["tools"].as_array().expect("tools array present");
        assert_eq!(tools.len(), 1);
        // Responses shape: flat fields, no Chat-Completions wrapper.
        assert_eq!(tools[0]["type"], "function");
        assert_eq!(tools[0]["name"], "web_search");
        assert_eq!(tools[0]["description"], "search the web");
        assert_eq!(tools[0]["parameters"]["properties"]["query"]["type"], "string");
        assert!(tools[0].get("function").is_none(), "must not nest under `function`: {}", tools[0]);
    }

    #[test]
    fn build_body_omits_tools_when_none() {
        let req = ChatRequest::new("gpt-5.5", vec![Message::user("hi")]);
        let body = client().build_body(&req, false);
        assert!(body.get("tools").is_none(), "body: {body}");
        let mut req = ChatRequest::new("gpt-5.5", vec![Message::user("hi")]);
        req.tools = Some(vec![]);
        let body = client().build_body(&req, false);
        assert!(body.get("tools").is_none(), "empty tools must be omitted: {body}");
    }

    #[test]
    fn parse_response_extracts_function_call_and_all_text_parts() {
        // Fixture Responses payload: one function_call item plus a
        // message item whose text is split across two output_text
        // parts (the old parser read only content[0] of the first
        // message and dropped calls entirely).
        let v = json!({
            "output": [
                {
                    "type": "function_call",
                    "call_id": "call_42",
                    "name": "web_search",
                    "arguments": "{\"query\":\"boom\"}"
                },
                {
                    "type": "message",
                    "role": "assistant",
                    "content": [
                        { "type": "output_text", "text": "Searching " },
                        { "type": "output_text", "text": "now." }
                    ]
                }
            ],
            "usage": {
                "input_tokens": 12,
                "output_tokens": 4,
                "input_tokens_details": { "cached_tokens": 9 },
                "output_tokens_details": { "reasoning_tokens": 3 }
            }
        });
        let (text, calls, usage) = CodexOAuthClient::parse_response(&v);
        assert_eq!(text, "Searching now.");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].id, "call_42");
        assert_eq!(calls[0].name, "web_search");
        assert_eq!(calls[0].arguments["query"], "boom");
        assert!(calls[0].args_error.is_none());
        let usage = usage.expect("usage");
        assert_eq!((usage.input_tokens, usage.output_tokens), (12, 4));
        // Cached-token detail rides along (subset of input_tokens).
        assert_eq!(usage.cache_read_tokens, 9);
        assert_eq!(usage.reasoning_tokens, 3);
    }

    #[test]
    fn parse_response_flags_malformed_arguments() {
        let v = json!({
            "output": [{
                "type": "function_call",
                "call_id": "call_bad",
                "name": "web_search",
                "arguments": "{not json"
            }]
        });
        let (_text, calls, _usage) = CodexOAuthClient::parse_response(&v);
        assert_eq!(calls.len(), 1);
        assert!(calls[0].args_error.is_some(), "malformed args must set args_error");
        assert_eq!(calls[0].arguments, json!({}));
    }

    #[test]
    fn parse_response_text_only_still_works() {
        let v = json!({
            "output": [{
                "type": "message",
                "content": [{ "type": "output_text", "text": "plain answer" }]
            }]
        });
        let (text, calls, usage) = CodexOAuthClient::parse_response(&v);
        assert_eq!(text, "plain answer");
        assert!(calls.is_empty());
        assert!(usage.is_none());
    }

    #[test]
    fn to_input_round_trips_tool_call_and_output() {
        let mut assistant = Message::assistant("");
        assistant.tool_calls = vec![ToolCall {
            id: "call_42".to_string(),
            name: "web_search".to_string(),
            arguments: json!({ "query": "boom" }),
            args_error: None,
            thought_signature: None,
        }];
        let messages = vec![
            Message::user("search boom"),
            assistant,
            Message::tool_result("call_42", "{\"hits\":3}"),
        ];
        let input = CodexOAuthClient::to_input(&messages);
        assert_eq!(input.len(), 3, "input: {input:?}");
        assert_eq!(input[0]["role"], "user");
        assert_eq!(input[1]["type"], "function_call");
        assert_eq!(input[1]["call_id"], "call_42");
        assert_eq!(input[1]["name"], "web_search");
        // Arguments are a JSON string on the Responses wire.
        let args: Value =
            serde_json::from_str(input[1]["arguments"].as_str().unwrap()).unwrap();
        assert_eq!(args["query"], "boom");
        assert_eq!(input[2]["type"], "function_call_output");
        assert_eq!(input[2]["call_id"], "call_42");
        assert_eq!(input[2]["output"], "{\"hits\":3}");
    }

    #[test]
    fn to_input_keeps_plain_messages_in_message_shape() {
        let input = CodexOAuthClient::to_input(&[
            Message::system("be helpful"),
            Message::assistant("sure thing"),
        ]);
        assert_eq!(input[0]["role"], "system");
        assert_eq!(input[1]["role"], "assistant");
        assert_eq!(input[1]["content"][0]["type"], "input_text");
        assert_eq!(input[1]["content"][0]["text"], "sure thing");
    }
}
