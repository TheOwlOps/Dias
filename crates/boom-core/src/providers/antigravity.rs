//! Antigravity provider client (Google's AI coding agent backend).
//!
//! Unlike other providers, Antigravity uses Google OAuth (not an API key).
//! The user authenticates once via Google; the refresh token is stored at
//! `$BOOM_HOME/antigravity.json` (0600) and access tokens are minted on demand.
//!
//! API: `POST https://daily-cloudcode-pa.googleapis.com/v1internal:generateContent`
//! and `:streamGenerateContent?alt=sse` for streaming, using Google's
//! `generateContent` wire format.
//!
//! Patterns learned from 9Router (MIT); rewritten for Boom's `LlmClient` trait.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::{
    drive_stream, ensure_success, gemini::GeminiClient, ChatRequest, ChatResponse, EventStream,
    LlmClient, Message, ProviderError, Role, SseEvent, StreamAccumulator, Usage,
};

// ---------------------------------------------------------------------------
// OAuth
// ---------------------------------------------------------------------------

/// Google OAuth client for Antigravity (public client ID, as used by 9Router).
const CLIENT_ID: &str =
    "1071006060591-tmhssin2h21lcre235vtolojh4g403ep.apps.googleusercontent.com";
const CLIENT_SECRET: &str = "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";
const AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const API_BASE: &str = "https://daily-cloudcode-pa.googleapis.com";
/// Where the Boom backend listens for the OAuth callback.
pub const CALLBACK_PORT: u16 = 18081;
pub const CALLBACK_PATH: &str = "/api/providers/antigravity/callback";

const SCOPES: &[&str] = &[
    "https://www.googleapis.com/auth/cloud-platform",
    "https://www.googleapis.com/auth/userinfo.email",
    "https://www.googleapis.com/auth/userinfo.profile",
];

fn token_path() -> std::path::PathBuf {
    crate::server::state::boom_home_dir().join("antigravity.json")
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AntigravityTokens {
    pub refresh_token: String,
    #[serde(default)]
    pub access_token: String,
    #[serde(default)]
    pub expires_at: i64,
    #[serde(default)]
    pub email: String,
    #[serde(default)]
    pub project_id: String,
}

impl AntigravityTokens {
    pub fn load() -> Option<Self> {
        std::fs::read_to_string(token_path())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .filter(|t: &Self| !t.refresh_token.is_empty())
    }

    pub fn save(&self) -> std::io::Result<()> {
        let path = token_path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let data = serde_json::to_string_pretty(self).unwrap_or_default();
        std::fs::write(&path, data)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }

    pub fn clear() {
        let _ = std::fs::remove_file(token_path());
    }

    pub fn is_expired(&self) -> bool {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        self.access_token.is_empty() || self.expires_at - 300 < now
    }

    pub fn is_connected(&self) -> bool {
        !self.refresh_token.is_empty()
    }
}

/// Build the Google OAuth URL the user opens in their browser.
pub fn auth_url(state: &str, port: u16) -> String {
    let redirect = format!("http://localhost:{port}{CALLBACK_PATH}");
    let q = [
        ("client_id", CLIENT_ID.to_string()),
        ("response_type", "code".to_string()),
        ("redirect_uri", redirect),
        ("scope", SCOPES.join(" ")),
        ("state", state.to_string()),
        ("access_type", "offline".to_string()),
        ("prompt", "consent".to_string()),
    ]
    .iter()
    .map(|(k, v)| format!("{k}={}", percent_encode(v)))
    .collect::<Vec<_>>()
    .join("&");
    format!("{AUTH_URL}?{q}")
}

fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Exchange an authorization code for tokens (stores them).
pub async fn exchange_code(code: &str, port: u16) -> Result<AntigravityTokens, ProviderError> {
    let redirect = format!("http://localhost:{port}{CALLBACK_PATH}");
    let client = reqwest::Client::new();
    let res = client
        .post(TOKEN_URL)
        .form(&[
            ("grant_type", "authorization_code"),
            ("client_id", CLIENT_ID),
            ("client_secret", CLIENT_SECRET),
            ("code", code),
            ("redirect_uri", redirect.as_str()),
        ])
        .send()
        .await
        .map_err(ProviderError::from_reqwest)?;
    if !res.status().is_success() {
        let status = res.status().as_u16();
        let body = res.text().await.unwrap_or_default();
        return Err(ProviderError::Api {
            status,
            message: format!("token exchange failed: {}", truncate(&body, 300)),
        });
    }
    let v: Value = res.json().await.map_err(|e| {
        ProviderError::Parse(format!("bad token response: {e}"))
    })?;
    let expires_in = v.get("expires_in").and_then(Value::as_i64).unwrap_or(3600);
    let tokens = AntigravityTokens {
        refresh_token: v
            .get("refresh_token")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        access_token: v
            .get("access_token")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        expires_at: now_secs() + expires_in,
        email: String::new(),
        project_id: String::new(),
    };
    if tokens.refresh_token.is_empty() {
        return Err(ProviderError::MissingKey(
            "no refresh token returned — re-authenticate with prompt=consent".to_string(),
        ));
    }
    tokens
        .save()
        .map_err(|e| ProviderError::Parse(format!("cannot save tokens: {e}")))?;
    Ok(tokens)
}

/// Refresh the access token in place (also persists).
pub async fn refresh_access_token(tokens: &mut AntigravityTokens) -> Result<(), ProviderError> {
    let client = reqwest::Client::new();
    let res = client
        .post(TOKEN_URL)
        .form(&[
            ("grant_type", "refresh_token"),
            ("client_id", CLIENT_ID),
            ("client_secret", CLIENT_SECRET),
            ("refresh_token", tokens.refresh_token.as_str()),
        ])
        .send()
        .await
        .map_err(ProviderError::from_reqwest)?;
    if !res.status().is_success() {
        let status = res.status().as_u16();
        let body = res.text().await.unwrap_or_default();
        // Refresh token revoked/expired → user must re-authenticate.
        if status == 400 || status == 401 {
            AntigravityTokens::clear();
        }
        return Err(ProviderError::Api {
            status,
            message: format!("token refresh failed: {}", truncate(&body, 300)),
        });
    }
    let v: Value = res.json().await.map_err(|e| {
        ProviderError::Parse(format!("bad refresh response: {e}"))
    })?;
    let expires_in = v.get("expires_in").and_then(Value::as_i64).unwrap_or(3600);
    tokens.access_token = v
        .get("access_token")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    tokens.expires_at = now_secs() + expires_in;
    if let Some(rt) = v.get("refresh_token").and_then(Value::as_str) {
        if !rt.is_empty() {
            tokens.refresh_token = rt.to_string();
        }
    }
    let _ = tokens.save();
    Ok(())
}

fn truncate(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

// ---------------------------------------------------------------------------
// The LLM client
// ---------------------------------------------------------------------------

/// A valid (access_token, project_id) pair for Antigravity, refreshing
/// when expired. Shared by the LLM client and model discovery.
pub async fn valid_access() -> Result<(String, String), ProviderError> {
    let mut tokens = AntigravityTokens::load().ok_or_else(|| {
        ProviderError::MissingKey(
            "Antigravity not connected — authenticate in Settings → Providers → Antigravity"
                .to_string(),
        )
    })?;
    if tokens.is_expired() {
        refresh_access_token(&mut tokens).await?;
    }
    Ok((tokens.access_token.clone(), tokens.project_id.clone()))
}

pub struct AntigravityClient {
    model: String,
    http: reqwest::Client,
}

impl AntigravityClient {
    pub fn new(model: String, timeout: Duration) -> Result<Self, ProviderError> {
        let http = reqwest::Client::builder()
            .timeout(timeout)
            .build()
            .map_err(ProviderError::from_reqwest)?;
        Ok(Self { model, http })
    }

    async fn access_token(&self) -> Result<(String, String), ProviderError> {
        valid_access().await
    }

    fn model_id(&self, req: &ChatRequest) -> String {
        let m = if req.model.trim().is_empty() {
            self.model.trim()
        } else {
            req.model.trim()
        };
        if m.is_empty() {
            "gemini-3-flash".to_string()
        } else {
            m.to_string()
        }
    }

    /// Boom messages → Google `contents[]` (+ optional system instruction).
    fn to_contents(messages: &[Message]) -> (Option<Value>, Vec<Value>) {
        let mut system_parts: Vec<Value> = Vec::new();
        let mut contents: Vec<Value> = Vec::new();
        for m in messages {
            match m.role {
                Role::System => system_parts.push(json!({ "text": m.content })),
                Role::User => contents.push(json!({
                    "role": "user",
                    "parts": [{ "text": m.content }],
                })),
                Role::Assistant => contents.push(json!({
                    "role": "model",
                    "parts": [{ "text": m.content }],
                })),
                Role::Tool => contents.push(json!({
                    "role": "user",
                    "parts": [{ "text": format!("Tool result:\n{}", m.content) }],
                })),
            }
        }
        let system = if system_parts.is_empty() {
            None
        } else {
            Some(json!({ "parts": system_parts }))
        };
        (system, contents)
    }

    fn build_body(&self, req: &ChatRequest, project_id: &str) -> Value {
        // Delegate the inner Gemini body to the shared Gemini helper so
        // tool declarations, function-call history and effort mapping
        // stay identical to the API-key Gemini provider.
        let helper = GeminiClient::new(
            "https://generativelanguage.googleapis.com",
            None,
            self.model_id(req),
            Duration::from_secs(30),
        );
        let request = match helper {
            Ok(h) => h.build_body(req),
            Err(_) => json!({ "contents": Self::to_contents(&req.messages).1 }),
        };
        json!({
            "model": self.model_id(req),
            "project": project_id,
            "request": request,
        })
    }

    /// Extract text + usage from a `generateContent` response chunk.
    /// Concatenates the text of every part except `thought` parts:
    /// thinking models put an (often empty) thought part FIRST, so
    /// reading only the first part silently drops the real answer.
    fn parse_chunk(v: &Value) -> (String, Option<Usage>) {
        let root = v.get("response").unwrap_or(v);
        let mut text = String::new();
        if let Some(parts) = root
            .get("candidates")
            .and_then(|c| c.as_array())
            .and_then(|a| a.first())
            .and_then(|c| c.get("content"))
            .and_then(|c| c.get("parts"))
            .and_then(|p| p.as_array())
        {
            for part in parts {
                if part.get("thought").and_then(Value::as_bool) == Some(true) {
                    continue;
                }
                if let Some(t) = part.get("text").and_then(Value::as_str) {
                    text.push_str(t);
                }
            }
        }
        let usage = root.get("usageMetadata").map(|u| Usage {
                input_tokens: u
                    .get("promptTokenCount")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
                output_tokens: u
                    .get("candidatesTokenCount")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                reasoning_tokens: 0,
            });
        (text, usage)
    }
}

/// Streaming accumulator for Antigravity SSE chunks.
struct AntigravityStreamAccum {
    out: Vec<Result<String, ProviderError>>,
    finished: bool,
}

impl AntigravityStreamAccum {
    fn new() -> Self {
        Self {
            out: Vec::new(),
            finished: false,
        }
    }
}

impl StreamAccumulator for AntigravityStreamAccum {
    fn feed(&mut self, event: &SseEvent) {
        if event.data.trim() == "[DONE]" {
            self.finished = true;
            return;
        }
        let Ok(v) = serde_json::from_str::<Value>(&event.data) else {
            return;
        };
        let (text, _) = AntigravityClient::parse_chunk(&v);
        if !text.is_empty() {
            let payload = json!({ "token": text }).to_string();
            self.out.push(Ok(payload));
        }
    }

    fn finish(&mut self) {
        self.finished = true;
        self.out
            .push(Ok(json!({ "done": true }).to_string()));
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
impl LlmClient for AntigravityClient {
    async fn complete(&self, req: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        let (token, project_id) = self.access_token().await?;
        let url = format!("{API_BASE}/v1internal:generateContent");
        let resp = self
            .http
            .post(&url)
            .bearer_auth(token)
            .header("User-Agent", "antigravity")
            .json(&self.build_body(req, &project_id))
            .send()
            .await
            .map_err(ProviderError::from_reqwest)?;
        let resp = ensure_success(resp, "antigravity", &self.model_id(req)).await?;
        let v: Value = resp
            .json()
            .await
            .map_err(|e| ProviderError::Parse(format!("bad response: {e}")))?;
        // Full Gemini parse of the unwrapped response: text, tool calls,
        // usage, finish reason — same semantics as the Gemini provider.
        let inner = v.get("response").cloned().unwrap_or(v);
        GeminiClient::parse_response(&inner)
    }

    async fn stream(&self, req: &ChatRequest) -> Result<EventStream, ProviderError> {
        let (token, project_id) = self.access_token().await?;
        let url = format!("{API_BASE}/v1internal:streamGenerateContent?alt=sse");
        let resp = self
            .http
            .post(&url)
            .bearer_auth(token)
            .header("User-Agent", "antigravity")
            .header("Accept", "text/event-stream")
            .json(&self.build_body(req, &project_id))
            .send()
            .await
            .map_err(ProviderError::from_reqwest)?;
        let resp = ensure_success(resp, "antigravity", &self.model_id(req)).await?;
        Ok(drive_stream(resp, AntigravityStreamAccum::new()))
    }

    fn provider_id(&self) -> &'static str {
        "antigravity"
    }

    fn default_model(&self) -> &str {
        if self.model.trim().is_empty() {
            "gemini-3-flash"
        } else {
            &self.model
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_url_uses_given_port() {
        let url = auth_url("teststate", 54321);
        // redirect_uri is URL-encoded: localhost%3A54321
        assert!(url.contains("54321"), "url: {url}");
        assert!(!url.contains("18081"), "url: {url}");
    }

    #[test]
    fn parse_chunk_skips_thought_part_and_reads_answer() {
        // Real shape returned by daily-cloudcode-pa for thinking models:
        // an empty thought part first, the answer in the second part.
        let v = json!({
            "response": {
                "candidates": [{
                    "content": {
                        "role": "model",
                        "parts": [
                            { "thought": true, "text": "" },
                            { "thoughtSignature": "abc", "text": "Tôi là một trợ lý AI." }
                        ]
                    },
                    "finishReason": "STOP"
                }],
                "usageMetadata": { "promptTokenCount": 20, "candidatesTokenCount": 12 }
            }
        });
        let (text, usage) = AntigravityClient::parse_chunk(&v);
        assert_eq!(text, "Tôi là một trợ lý AI.");
        let usage = usage.expect("usage parsed");
        assert_eq!(usage.input_tokens, 20);
        assert_eq!(usage.output_tokens, 12);
    }

    #[test]
    fn parse_chunk_concatenates_multiple_text_parts() {
        let v = json!({
            "candidates": [{
                "content": { "parts": [{ "text": "Hello " }, { "text": "world" }] }
            }]
        });
        let (text, _) = AntigravityClient::parse_chunk(&v);
        assert_eq!(text, "Hello world");
    }

    #[test]
    fn build_body_wraps_and_declares_tools() {
        let client = AntigravityClient::new("gemini-3-flash".to_string(), Duration::from_secs(30))
            .expect("client");
        let mut req = ChatRequest::new(
            "gemini-3-flash",
            vec![Message::user("hi")],
        );
        req.tools = Some(vec![crate::providers::types::ToolSpec {
            name: "web_search".to_string(),
            description: Some("search the web".to_string()),
            parameters: json!({ "type": "object", "properties": {} }),
        }]);
        let body = client.build_body(&req, "proj-1");
        assert_eq!(body["model"], "gemini-3-flash");
        assert_eq!(body["project"], "proj-1");
        let tools = &body["request"]["tools"];
        assert!(tools.is_array() && !tools.as_array().unwrap().is_empty(), "tools: {tools}");
    }
}
