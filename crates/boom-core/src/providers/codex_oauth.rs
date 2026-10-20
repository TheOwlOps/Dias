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
    StreamAccumulator, Usage,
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
    fn to_input(messages: &[Message]) -> Vec<Value> {
        messages
            .iter()
            .map(|m| {
                let role = match m.role {
                    Role::System => "system",
                    Role::User => "user",
                    Role::Assistant => "assistant",
                    Role::Tool => "user",
                };
                let mut content = vec![json!({ "type": "input_text", "text": m.content })];
                // Vision input (Responses API shape).
                for img in &m.images {
                    content.push(json!({
                        "type": "input_image",
                        "image_url": img.data_url(),
                    }));
                }
                json!({
                    "role": role,
                    "content": content,
                })
            })
            .collect()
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
        body
    }

    fn parse_response(v: &Value) -> (String, Option<Usage>) {
        // Responses API: output[] with message/content[].
        let text = v
            .get("output")
            .and_then(Value::as_array)
            .and_then(|a| {
                a.iter().find_map(|o| {
                    if o.get("type").and_then(Value::as_str) == Some("message") {
                        o.get("content")
                            .and_then(Value::as_array)
                            .and_then(|c| c.first())
                            .and_then(|p| p.get("text"))
                            .and_then(Value::as_str)
                    } else {
                        None
                    }
                })
            })
            .unwrap_or_default()
            .to_string();
        let usage = v.get("usage").map(|u| Usage {
            input_tokens: u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0),
            output_tokens: u
                .get("output_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
        });
        (text, usage)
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
        let (text, usage) = Self::parse_response(&v);
        Ok(ChatResponse {
            content: text,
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
