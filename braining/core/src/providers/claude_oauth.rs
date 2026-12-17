//! Claude OAuth provider (Claude Pro/Max subscription via OAuth).
//!
//! Uses the standard Anthropic `/v1/messages` API but authenticates with an
//! OAuth bearer token instead of an `x-api-key`. Reuses the Anthropic client's
//! message format helpers.
//!
//! OAuth config learned from 9Router (MIT); rewritten for Dias.

use std::time::Duration;

use super::{
    anthropic::AnthropicClient,
    drive_stream,
    oauth::{self, OAuthConfig},
    ChatRequest, ChatResponse, EventStream, LlmClient, ProviderError,
};

/// OAuth config for Claude (public values from 9Router).
pub static CLAUDE_OAUTH_CONFIG: OAuthConfig = OAuthConfig {
    provider_id: "claude-oauth",
    client_id: "9d1c250a-e61b-44d9-88ed-5944d1962f5e",
    client_secret: None,
    authorize_url: "https://claude.ai/oauth/authorize",
    token_url: "https://console.anthropic.com/v1/oauth/token",
    scopes: &["org:create_api_key", "user:profile", "user:inference"],
    pkce: true,
    extra_params: &[("code", "true")],
    fixed_redirect_uri: None,
    fetch_userinfo_email: false,
};

/// Claude via OAuth subscription.
pub struct ClaudeOAuthClient {
    model: String,
    http: reqwest::Client,
}

impl ClaudeOAuthClient {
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
                "claude-sonnet-5-5".to_string()
            } else {
                self.model.clone()
            }
        } else {
            req.model.clone()
        }
    }

    /// Build the request with OAuth bearer auth.
    fn request_builder(
        &self,
        url: &str,
        token: &str,
        body: serde_json::Value,
        stream: bool,
    ) -> reqwest::RequestBuilder {
        let mut rb = self
            .http
            .post(url)
            .bearer_auth(token)
            .header("anthropic-version", "2023-06-01")
            .header(
                "anthropic-beta",
                "oauth-2025-04-20,claude-code-20250219",
            )
            .header("content-type", "application/json")
            .json(&body);
        if stream {
            rb = rb.header("accept", "text/event-stream");
        }
        rb
    }
}

#[async_trait::async_trait]
impl LlmClient for ClaudeOAuthClient {
    async fn complete(&self, req: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        let token = oauth::access_token(&CLAUDE_OAUTH_CONFIG).await?;
        let model = self.model_id(req);
        // Reuse Anthropic's body builder via a throwaway client.
        let helper = AnthropicClient::new(
            "https://api.anthropic.com",
            None,
            model.to_string(),
            Duration::from_secs(30),
        )?;
        let body = helper.build_body(req, &model, false);
        let resp = self
            .request_builder("https://api.anthropic.com/v1/messages", &token, body, false)
            .send()
            .await
            .map_err(ProviderError::from_reqwest)?;
        let resp = super::ensure_success(resp, "claude-oauth", &model).await?;
        super::plan_usage::record_claude(resp.headers());
        let v: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| ProviderError::Parse(format!("bad response: {e}")))?;
        AnthropicClient::parse_response(&v)
    }

    async fn stream(&self, req: &ChatRequest) -> Result<EventStream, ProviderError> {
        let token = oauth::access_token(&CLAUDE_OAUTH_CONFIG).await?;
        let model = self.model_id(req);
        let helper = AnthropicClient::new(
            "https://api.anthropic.com",
            None,
            model.to_string(),
            Duration::from_secs(30),
        )?;
        let body = helper.build_body(req, &model, true);
        let resp = self
            .request_builder("https://api.anthropic.com/v1/messages", &token, body, true)
            .send()
            .await
            .map_err(ProviderError::from_reqwest)?;
        let resp = super::ensure_success(resp, "claude-oauth", &model).await?;
        super::plan_usage::record_claude(resp.headers());
        // Reuse the Anthropic stream accumulator.
        Ok(drive_stream(
            resp,
            super::anthropic::AnthropicStreamAccum::new(),
        ))
    }

    fn provider_id(&self) -> &'static str {
        "claude-oauth"
    }

    fn default_model(&self) -> &str {
        if self.model.trim().is_empty() {
            "claude-sonnet-5-5"
        } else {
            &self.model
        }
    }
}
