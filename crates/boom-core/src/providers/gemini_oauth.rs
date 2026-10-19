//! Gemini OAuth provider (Google AI subscription via OAuth).
//!
//! Uses the Gemini `generateContent` API at `cloudcode-pa.googleapis.com`
//! with an OAuth bearer token instead of an API key. Reuses the Gemini
//! client's message format helpers.
//!
//! OAuth config learned from 9Router (MIT); rewritten for Boom.

use std::time::Duration;

use super::{
    drive_stream,
    gemini::GeminiClient,
    oauth::{self, OAuthConfig},
    ChatRequest, ChatResponse, EventStream, LlmClient, ProviderError,
};

/// OAuth config for Gemini (public Google CLI client, from 9Router).
pub static GEMINI_OAUTH_CONFIG: OAuthConfig = OAuthConfig {
    provider_id: "gemini-oauth",
    client_id: "681255809395-oo8ft2oprdrnp9e3aqf6av3hmdib135j.apps.googleusercontent.com",
    client_secret: Some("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"),
    authorize_url: "https://accounts.google.com/o/oauth2/v2/auth",
    token_url: "https://oauth2.googleapis.com/token",
    scopes: &[
        "https://www.googleapis.com/auth/cloud-platform",
        "https://www.googleapis.com/auth/userinfo.email",
        "https://www.googleapis.com/auth/userinfo.profile",
    ],
    pkce: false,
    extra_params: &[],
};

const API_BASE: &str = "https://cloudcode-pa.googleapis.com";

/// Gemini via OAuth subscription.
pub struct GeminiOAuthClient {
    model: String,
    http: reqwest::Client,
}

impl GeminiOAuthClient {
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
                "gemini-3.8-flash".to_string()
            } else {
                self.model.clone()
            }
        } else {
            req.model.clone()
        }
    }
}

#[async_trait::async_trait]
impl LlmClient for GeminiOAuthClient {
    async fn complete(&self, req: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        let token = oauth::access_token(&GEMINI_OAUTH_CONFIG).await?;
        let model = self.model_id(req);
        // Reuse Gemini's body builder via a throwaway client.
        let helper = GeminiClient::new(
            "https://generativelanguage.googleapis.com",
            None,
            model.clone(),
            Duration::from_secs(30),
        )?;
        let body = helper.build_body(req);
        let url = format!("{API_BASE}/v1internal:generateContent");
        let resp = self
            .http
            .post(&url)
            .bearer_auth(token)
            .header("User-Agent", "google-genai-sdk/1.41.0")
            .json(&body)
            .send()
            .await
            .map_err(ProviderError::from_reqwest)?;
        let resp = super::ensure_success(resp, "gemini-oauth", &model).await?;
        let v: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| ProviderError::Parse(format!("bad response: {e}")))?;
        GeminiClient::parse_response(&v)
    }

    async fn stream(&self, req: &ChatRequest) -> Result<EventStream, ProviderError> {
        let token = oauth::access_token(&GEMINI_OAUTH_CONFIG).await?;
        let model = self.model_id(req);
        let helper = GeminiClient::new(
            "https://generativelanguage.googleapis.com",
            None,
            model.clone(),
            Duration::from_secs(30),
        )?;
        let body = helper.build_body(req);
        let url = format!("{API_BASE}/v1internal:streamGenerateContent?alt=sse");
        let resp = self
            .http
            .post(&url)
            .bearer_auth(token)
            .header("User-Agent", "google-genai-sdk/1.41.0")
            .header("Accept", "text/event-stream")
            .json(&body)
            .send()
            .await
            .map_err(ProviderError::from_reqwest)?;
        let resp = super::ensure_success(resp, "gemini-oauth", &model).await?;
        Ok(drive_stream(resp, super::gemini::GeminiStreamAccum::new()))
    }

    fn provider_id(&self) -> &'static str {
        "gemini-oauth"
    }

    fn default_model(&self) -> &str {
        if self.model.trim().is_empty() {
            "gemini-3.8-flash"
        } else {
            &self.model
        }
    }
}
