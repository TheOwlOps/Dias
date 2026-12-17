//! Gemini OAuth provider (Google AI subscription via OAuth).
//!
//! Uses the Gemini `generateContent` API at `cloudcode-pa.googleapis.com`
//! with an OAuth bearer token instead of an API key. Reuses the Gemini
//! client's message format helpers.
//!
//! The `v1internal` endpoints do NOT accept a bare Gemini body: requests
//! must be wrapped as `{model, project, request}` and responses arrive
//! wrapped as `{response: ...}` (same envelope as Antigravity). The
//! project id comes from `v1internal:loadCodeAssist`; without one Google
//! answers 403 SUBSCRIPTION_REQUIRED. Note Google has retired the
//! Gemini CLI free tier for individuals (loadCodeAssist reports the
//! free tier ineligible, "migrate to Antigravity"), so in practice this
//! provider serves accounts holding a Code Assist license.
//!
//! OAuth config learned from 9Router (MIT); rewritten for Dias.

use std::sync::Mutex;
use std::time::Duration;

use serde_json::{json, Value};

use super::{
    drive_stream,
    gemini::{GeminiClient, GeminiStreamAccum},
    oauth::{self, OAuthConfig},
    ChatRequest, ChatResponse, EventStream, LlmClient, ProviderError, SseEvent, StreamAccumulator,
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
    pkce: true,
    // Google only issues a refresh token when the authorize request
    // asks for offline access with an explicit consent prompt. The
    // generic builder appends `extra_params` verbatim even on the
    // PKCE branch, so gemini carries both alongside its S256 PKCE —
    // claude/codex declare no such params and stay untouched.
    extra_params: &[("access_type", "offline"), ("prompt", "consent")],
    fixed_redirect_uri: None,
    fetch_userinfo_email: true,
};

const API_BASE: &str = "https://cloudcode-pa.googleapis.com";

/// Process-wide cache for the loadCodeAssist project id. `None` inside
/// means discovery ran and the account has no provisioned project.
static PROJECT_CACHE: Mutex<Option<Option<String>>> = Mutex::new(None);

/// Extract the project id from a `loadCodeAssist` response. The field
/// arrives either as a plain string (possibly `projects/<id>`) or as an
/// object with an `id`.
pub(crate) fn parse_project_id(v: &Value) -> Option<String> {
    match v.get("cloudaicompanionProject")? {
        Value::String(s) => {
            let id = s.strip_prefix("projects/").unwrap_or(s).trim();
            if id.is_empty() {
                None
            } else {
                Some(id.to_string())
            }
        }
        Value::Object(o) => o
            .get("id")
            .and_then(|i| i.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        _ => None,
    }
}

/// Wrap a bare Gemini body in the v1internal envelope.
pub(crate) fn wrap_body(model: &str, project: &str, inner: Value) -> Value {
    json!({
        "model": model,
        "project": project,
        "request": inner,
    })
}

/// Unwrap a v1internal response envelope (`{response: ...}`).
pub(crate) fn unwrap_response(v: Value) -> Value {
    match v.get("response") {
        Some(r) => r.clone(),
        None => v,
    }
}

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

    /// The account's Cloud AI Companion project id, discovered via
    /// loadCodeAssist and cached for the process lifetime. Empty string
    /// when the account has none (Google then answers with its real
    /// license error, which we surface as-is).
    async fn project_id(&self, token: &str) -> String {
        if let Ok(guard) = PROJECT_CACHE.lock() {
            if let Some(cached) = guard.as_ref() {
                return cached.clone().unwrap_or_default();
            }
        }
        let found = self.discover_project(token).await;
        if let Ok(mut guard) = PROJECT_CACHE.lock() {
            *guard = Some(found.clone());
        }
        found.unwrap_or_default()
    }

    async fn discover_project(&self, token: &str) -> Option<String> {
        let url = format!("{API_BASE}/v1internal:loadCodeAssist");
        let resp = self
            .http
            .post(&url)
            .bearer_auth(token)
            .header("User-Agent", "google-genai-sdk/1.41.0")
            .json(&json!({
                "metadata": {
                    "ideType": "GEMINI_CLI",
                    "platform": "PLATFORM_UNSPECIFIED",
                    "pluginType": "GEMINI",
                }
            }))
            .send()
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let v: Value = resp.json().await.ok()?;
        parse_project_id(&v)
    }

    /// Bare Gemini body built by the shared Gemini helper.
    fn bare_body(&self, req: &ChatRequest, model: &str) -> Result<Value, ProviderError> {
        let helper = GeminiClient::new(
            "https://generativelanguage.googleapis.com",
            None,
            model.to_string(),
            Duration::from_secs(30),
        )?;
        Ok(helper.build_body(req))
    }
}

/// Streaming accumulator for CloudCode SSE: each frame wraps the real
/// Gemini chunk in a `response` field, so unwrap before delegating to
/// the standard Gemini accumulator (which also handles in-band errors).
struct CloudCodeStreamAccum {
    inner: GeminiStreamAccum,
}

impl StreamAccumulator for CloudCodeStreamAccum {
    fn feed(&mut self, event: &SseEvent) {
        let data = event.data.trim();
        if !data.is_empty() && data != "[DONE]" {
            if let Ok(v) = serde_json::from_str::<Value>(data) {
                if let Some(resp) = v.get("response") {
                    let ev = SseEvent {
                        event: event.event.clone(),
                        data: resp.to_string(),
                    };
                    self.inner.feed(&ev);
                    return;
                }
            }
        }
        self.inner.feed(event);
    }

    fn finish(&mut self) {
        self.inner.finish();
    }

    fn pop(&mut self) -> Option<Result<String, ProviderError>> {
        self.inner.pop()
    }

    fn is_done(&self) -> bool {
        self.inner.is_done()
    }

    fn push_transport_error(&mut self, e: ProviderError) {
        self.inner.push_transport_error(e);
    }
}

#[async_trait::async_trait]
impl LlmClient for GeminiOAuthClient {
    async fn complete(&self, req: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        let token = oauth::access_token(&GEMINI_OAUTH_CONFIG).await?;
        let model = self.model_id(req);
        let project = self.project_id(&token).await;
        let body = wrap_body(&model, &project, self.bare_body(req, &model)?);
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
        let v: Value = resp
            .json()
            .await
            .map_err(|e| ProviderError::Parse(format!("bad response: {e}")))?;
        GeminiClient::parse_response(&unwrap_response(v))
    }

    async fn stream(&self, req: &ChatRequest) -> Result<EventStream, ProviderError> {
        let token = oauth::access_token(&GEMINI_OAUTH_CONFIG).await?;
        let model = self.model_id(req);
        let project = self.project_id(&token).await;
        let body = wrap_body(&model, &project, self.bare_body(req, &model)?);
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
        Ok(drive_stream(
            resp,
            CloudCodeStreamAccum {
                inner: GeminiStreamAccum::new(),
            },
        ))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gemini_oauth_config_enables_pkce() {
        // Google supports S256 PKCE; the generic OAuth route generates
        // and stores the verifier whenever cfg.pkce is set, and the
        // shared framework adds the challenge/verifier to the flow.
        assert!(GEMINI_OAUTH_CONFIG.pkce);
        let url = oauth::auth_url(
            &GEMINI_OAUTH_CONFIG,
            "http://localhost:18080/api/oauth/gemini-oauth/callback",
            "teststate",
            Some(&oauth::Pkce::generate()),
        );
        assert!(url.contains("code_challenge="), "url: {url}");
        assert!(url.contains("code_challenge_method=S256"), "url: {url}");
    }

    #[test]
    fn gemini_authorize_url_carries_offline_params_alongside_pkce() {
        // The official gemini-cli sends `access_type=offline` and
        // 9Router sends both offline params; without them Google
        // issues no refresh token. They must coexist with S256 PKCE.
        let url = oauth::auth_url(
            &GEMINI_OAUTH_CONFIG,
            "http://localhost:18080/api/oauth/gemini-oauth/callback",
            "teststate",
            Some(&oauth::Pkce::generate()),
        );
        assert!(url.contains("access_type=offline"), "url: {url}");
        assert!(url.contains("prompt=consent"), "url: {url}");
        assert!(url.contains("code_challenge="), "url: {url}");
        assert!(url.contains("code_challenge_method=S256"), "url: {url}");
    }

    #[test]
    fn claude_and_codex_authorize_urls_do_not_gain_offline_params() {
        for cfg in [
            &crate::providers::claude_oauth::CLAUDE_OAUTH_CONFIG,
            &crate::providers::codex_oauth::CODEX_OAUTH_CONFIG,
        ] {
            let url = oauth::auth_url(
                cfg,
                "http://localhost:18080/callback",
                "teststate",
                Some(&oauth::Pkce::generate()),
            );
            assert!(
                !url.contains("access_type"),
                "{} url must not gain access_type: {url}",
                cfg.provider_id
            );
            assert!(
                !url.contains("prompt=consent"),
                "{} url must not gain prompt=consent: {url}",
                cfg.provider_id
            );
        }
    }
}
