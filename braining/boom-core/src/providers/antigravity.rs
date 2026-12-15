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
        let data = serde_json::to_string_pretty(self).unwrap_or_default();
        // Atomic + owner-only via the shared helper (tmp + rename,
        // 0600 from creation) — same reasoning as
        // `providers::oauth::OAuthTokens::save`.
        let dir = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| std::path::PathBuf::from("."));
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .ok_or_else(|| std::io::Error::other("antigravity token path has no file name"))?;
        crate::server::state::atomic_write_secret(&dir, &name, &data)?;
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

/// Build the Google OAuth URL the user opens in their browser. When
/// `pkce` is given, adds the S256 `code_challenge` params (PKCE).
pub fn auth_url(state: &str, port: u16, pkce: Option<&super::oauth::Pkce>) -> String {
    let redirect = format!("http://localhost:{port}{CALLBACK_PATH}");
    let mut params: Vec<(&str, String)> = vec![
        ("client_id", CLIENT_ID.to_string()),
        ("response_type", "code".to_string()),
        ("redirect_uri", redirect),
        ("scope", SCOPES.join(" ")),
        ("state", state.to_string()),
        ("access_type", "offline".to_string()),
        ("prompt", "consent".to_string()),
    ];
    if let Some(pkce) = pkce {
        params.push(("code_challenge", pkce.challenge.clone()));
        params.push(("code_challenge_method", "S256".to_string()));
    }
    let q = params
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

/// Exchange an authorization code for tokens (stores them). When `pkce`
/// is given, sends its `code_verifier` (PKCE).
pub async fn exchange_code(
    code: &str,
    port: u16,
    pkce: Option<&super::oauth::Pkce>,
) -> Result<AntigravityTokens, ProviderError> {
    exchange_code_at(
        code,
        port,
        pkce,
        TOKEN_URL,
        super::oauth::GOOGLE_USERINFO_URL,
    )
    .await
}

/// URL-injectable variant of [`exchange_code`] (tests point the token
/// and userinfo endpoints at mocks; mirrors `refresh_access_token_at`).
async fn exchange_code_at(
    code: &str,
    port: u16,
    pkce: Option<&super::oauth::Pkce>,
    token_url: &str,
    userinfo_url: &str,
) -> Result<AntigravityTokens, ProviderError> {
    let redirect = format!("http://localhost:{port}{CALLBACK_PATH}");
    let mut form: Vec<(&str, &str)> = vec![
        ("grant_type", "authorization_code"),
        ("client_id", CLIENT_ID),
        ("client_secret", CLIENT_SECRET),
        ("code", code),
        ("redirect_uri", redirect.as_str()),
    ];
    if let Some(pkce) = pkce {
        form.push(("code_verifier", pkce.verifier.as_str()));
    }
    let client = reqwest::Client::new();
    let res = client
        .post(token_url)
        .form(&form)
        .send()
        .await
        .map_err(ProviderError::from_reqwest)?;
    if !res.status().is_success() {
        let status = res.status().as_u16();
        let body = res.text().await.unwrap_or_default();
        return Err(ProviderError::Api {
            retry_after: None,
            status,
            message: format!("token exchange failed: {}", truncate(&body, 300)),
        });
    }
    let v: Value = res.json().await.map_err(|e| {
        ProviderError::Parse(format!("bad token response: {e}"))
    })?;
    let expires_in = v.get("expires_in").and_then(Value::as_i64).unwrap_or(3600);
    let mut tokens = AntigravityTokens {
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
        // Identity from the token response itself (usually empty:
        // Google only issues an `id_token` when the `openid` scope is
        // requested and Antigravity's scope set has none). The
        // userinfo fetch below fills the email in that case.
        email: super::oauth::identity_from_token_response(&v).0,
        project_id: String::new(),
    };
    if tokens.refresh_token.is_empty() {
        return Err(ProviderError::MissingKey(
            "no refresh token returned — re-authenticate with prompt=consent".to_string(),
        ));
    }
    // Best-effort Google userinfo identity (shared helper with the
    // generic OAuth path): fetched before the single save below so
    // the stored record carries the email atomically. Any failure
    // leaves the email empty and never fails the connect.
    if tokens.email.is_empty() {
        if let Some(email) =
            super::oauth::fetch_userinfo_email_at(userinfo_url, &tokens.access_token).await
        {
            tokens.email = email;
        }
    }
    tokens
        .save()
        .map_err(|e| ProviderError::Parse(format!("cannot save tokens: {e}")))?;
    Ok(tokens)
}

/// Single-flight lock for the Antigravity refresh sequence (H5 twin
/// of the generic OAuth fix in `oauth.rs`): there is exactly one
/// Antigravity token record, so one process-wide lock suffices. Held
/// across the whole load→refresh→save sequence in `valid_access`.
static REFRESH_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Whether a failed refresh may delete the stored credentials:
/// only when disk still holds the exact refresh token this attempt
/// presented (see `oauth::should_clear_on_refresh_failure`).
fn should_clear_on_refresh_failure(presented: &str, on_disk: Option<&AntigravityTokens>) -> bool {
    match on_disk {
        Some(disk) => disk.refresh_token == presented,
        None => false,
    }
}

/// Refresh the access token in place (also persists).
pub async fn refresh_access_token(tokens: &mut AntigravityTokens) -> Result<(), ProviderError> {
    let _guard = REFRESH_LOCK.lock().await;
    refresh_access_token_at(tokens, TOKEN_URL).await
}

async fn refresh_access_token_at(
    tokens: &mut AntigravityTokens,
    token_url: &str,
) -> Result<(), ProviderError> {
    // Captured up front for the clear-on-failure guard.
    let presented_refresh_token = tokens.refresh_token.clone();
    let client = reqwest::Client::new();
    let res = client
        .post(token_url)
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
        // H5 guard: only clear when disk still holds the token WE
        // presented — a concurrent winner's rotated record survives.
        if status == 400 || status == 401 {
            let on_disk = AntigravityTokens::load();
            if should_clear_on_refresh_failure(&presented_refresh_token, on_disk.as_ref()) {
                AntigravityTokens::clear();
            }
        }
        return Err(ProviderError::Api {
            retry_after: None,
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
    // Save failures propagate (H5): a swallowed failure makes the
    // next call re-present a possibly-rotated-away refresh token.
    tokens
        .save()
        .map_err(|e| ProviderError::Parse(format!("cannot save tokens: {e}")))?;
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
    valid_access_at(TOKEN_URL).await
}

async fn valid_access_at(token_url: &str) -> Result<(String, String), ProviderError> {
    // Single-flight (H5): lock across load→refresh→save, and load
    // only AFTER acquiring — a waiter re-reads the winner's fresh
    // tokens and skips its own refresh entirely.
    let _guard = REFRESH_LOCK.lock().await;
    let mut tokens = AntigravityTokens::load().ok_or_else(|| {
        ProviderError::MissingKey(
            "Antigravity not connected — authenticate in Settings → Providers → Antigravity"
                .to_string(),
        )
    })?;
    if tokens.is_expired() {
        refresh_access_token_at(&mut tokens, token_url).await?;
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
    /// Returns (answer text, usage, thought text). Thought parts are
    /// kept OUT of the answer text and surfaced separately so the UI
    /// can stream the model's reasoning.
    fn parse_chunk(v: &Value) -> (String, Option<Usage>, String) {
        let root = v.get("response").unwrap_or(v);
        let mut text = String::new();
        let mut thought = String::new();
        if let Some(parts) = root
            .get("candidates")
            .and_then(|c| c.as_array())
            .and_then(|a| a.first())
            .and_then(|c| c.get("content"))
            .and_then(|c| c.get("parts"))
            .and_then(|p| p.as_array())
        {
            for part in parts {
                if let Some(t) = part.get("text").and_then(Value::as_str) {
                    if part.get("thought").and_then(Value::as_bool) == Some(true) {
                        thought.push_str(t);
                    } else {
                        text.push_str(t);
                    }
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
                // Code Assist reports implicit prompt-cache hits as
                // `cachedContentTokenCount` (a subset of
                // promptTokenCount, same accounting as Gemini). It
                // used to be dropped here, which made Antigravity
                // cache hit-rate invisible in the usage ledger.
                cache_read_tokens: u
                    .get("cachedContentTokenCount")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
                cache_write_tokens: 0,
                reasoning_tokens: u
                    .get("thoughtsTokenCount")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
            });
        (text, usage, thought)
    }
}

/// Streaming accumulator for Antigravity SSE chunks.
struct AntigravityStreamAccum {
    out: Vec<Result<String, ProviderError>>,
    finished: bool,
    /// Function calls seen in the chunks, emitted once at finish —
    /// without these, a streamed turn could never call tools (the
    /// accumulator used to forward text only).
    calls: Vec<crate::providers::ToolCall>,
    usage: Option<crate::providers::Usage>,
    last_signature: Option<String>,
}

impl AntigravityStreamAccum {
    fn new() -> Self {
        Self {
            out: Vec::new(),
            finished: false,
            calls: Vec::new(),
            usage: None,
            last_signature: None,
        }
    }

    /// Collect functionCall parts from one chunk, mirroring the
    /// Gemini response parser (incl. thoughtSignature carry-over).
    fn collect_calls(&mut self, v: &Value) {
        let root = v.get("response").unwrap_or(v);
        let Some(parts) = root
            .get("candidates")
            .and_then(|c| c.as_array())
            .and_then(|a| a.first())
            .and_then(|c| c.get("content"))
            .and_then(|c| c.get("parts"))
            .and_then(|p| p.as_array())
        else {
            return;
        };
        for part in parts {
            if let Some(sig) = part.get("thoughtSignature").and_then(|s| s.as_str()) {
                self.last_signature = Some(sig.to_string());
            }
            if let Some(fc) = part.get("functionCall") {
                self.calls.push(crate::providers::ToolCall {
                    // Prefer the backend's own call id when it sends one:
                    // for non-Gemini models the translated tool_use id
                    // must round-trip into history verbatim, or the next
                    // request is rejected with HTTP 400.
                    id: fc
                        .get("id")
                        .and_then(|i| i.as_str())
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .unwrap_or_else(|| format!("call_{}", self.calls.len())),
                    name: fc
                        .get("name")
                        .and_then(|n| n.as_str())
                        .unwrap_or("")
                        .to_string(),
                    arguments: fc
                        .get("args")
                        .cloned()
                        .unwrap_or_else(|| Value::Object(Default::default())),
                    args_error: None,
                    thought_signature: part
                        .get("thoughtSignature")
                        .and_then(|s| s.as_str())
                        .map(str::to_string)
                        .or_else(|| self.last_signature.clone()),
                });
            }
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
        let (text, usage, thought) = AntigravityClient::parse_chunk(&v);
        if usage.is_some() {
            self.usage = usage;
        }
        self.collect_calls(&v);
        if !thought.is_empty() {
            self.out.push(Ok(crate::providers::StreamEvent::Reasoning {
                text: thought,
            }
            .to_json_string()));
        }
        if !text.is_empty() {
            let payload = json!({ "token": text }).to_string();
            self.out.push(Ok(payload));
        }
    }

    fn finish(&mut self) {
        self.finished = true;
        if !self.calls.is_empty() {
            let calls = std::mem::take(&mut self.calls);
            self.out.push(Ok(crate::providers::StreamEvent::ToolCalls {
                calls,
            }
            .to_json_string()));
            self.out.push(Ok(crate::providers::StreamEvent::Done {
                usage: self.usage.take(),
                thought: None,
            }
            .to_json_string()));
        } else {
            // Text-only finish: carry the collected usage here too.
            // The legacy `{ "done": true }` shape dropped it, so every
            // text-final step (a chief's triage/synthesis, any plain
            // answer) recorded NOTHING in the usage ledger — the
            // group-diet measurement (2026-11-15) found whole turns
            // invisible and tool-using turns undercounted by their
            // final step. `usage` stays `None` when no chunk carried
            // usageMetadata — absence is still never fabricated.
            self.out.push(Ok(crate::providers::StreamEvent::Done {
                usage: self.usage.take(),
                thought: None,
            }
            .to_json_string()));
        }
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
        let url = auth_url("teststate", 54321, None);
        // redirect_uri is URL-encoded: localhost%3A54321
        assert!(url.contains("54321"), "url: {url}");
        assert!(!url.contains("18081"), "url: {url}");
        // No PKCE params when no Pkce is passed.
        assert!(!url.contains("code_challenge"), "url: {url}");
    }

    #[test]
    fn auth_url_adds_pkce_challenge_when_given() {
        let pkce = crate::providers::oauth::Pkce::generate();
        let url = auth_url("teststate", 54321, Some(&pkce));
        assert!(url.contains("code_challenge_method=S256"), "url: {url}");
        assert!(
            url.contains(&format!("code_challenge={}", pkce.challenge)),
            "url: {url}"
        );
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
                            { "thought": true, "text": "dang nghi cach tra loi" },
                            { "thoughtSignature": "abc", "text": "Tôi là một trợ lý AI." }
                        ]
                    },
                    "finishReason": "STOP"
                }],
                "usageMetadata": { "promptTokenCount": 20, "candidatesTokenCount": 12, "cachedContentTokenCount": 15, "thoughtsTokenCount": 6 }
            }
        });
        let (text, usage, thought) = AntigravityClient::parse_chunk(&v);
        assert_eq!(text, "Tôi là một trợ lý AI.");
        // Thought text is captured separately, never mixed into the answer.
        assert_eq!(thought, "dang nghi cach tra loi");
        let usage = usage.expect("usage parsed");
        assert_eq!(usage.input_tokens, 20);
        assert_eq!(usage.output_tokens, 12);
        // Implicit-cache hits and thought tokens are parsed, not zeroed.
        assert_eq!(usage.cache_read_tokens, 15);
        assert_eq!(usage.reasoning_tokens, 6);
    }

    #[test]
    fn parse_chunk_concatenates_multiple_text_parts() {
        let v = json!({
            "candidates": [{
                "content": { "parts": [{ "text": "Hello " }, { "text": "world" }] }
            }]
        });
        let (text, _, _) = AntigravityClient::parse_chunk(&v);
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

    #[test]
    fn build_body_carries_tool_call_ids_in_history() {
        // Regression for the non-Gemini HTTP 400: the wrapped Code Assist
        // body must carry each historical call's id, or the backend's
        // Anthropic/OpenAI translation rejects the request once a tool
        // round-trip enters the history.
        let client = AntigravityClient::new("claude-sonnet-4-6".to_string(), Duration::from_secs(30))
            .expect("client");
        let mut assistant = Message::new(Role::Assistant, "");
        assistant.tool_calls = vec![crate::providers::ToolCall {
            id: "call_0".to_string(),
            name: "file_write".to_string(),
            arguments: json!({"path": "contract-proof.txt"}),
            args_error: None,
            thought_signature: None,
        }];
        let req = ChatRequest::new(
            "claude-sonnet-4-6",
            vec![
                Message::user("write the file"),
                assistant,
                Message::tool_result("call_0", "{\"ok\": true}"),
            ],
        );
        let body = client.build_body(&req, "proj-1");
        let contents = body["request"]["contents"].as_array().expect("contents");
        let model_parts = &contents[1]["parts"];
        assert_eq!(model_parts[0]["functionCall"]["id"], json!("call_0"));
        assert_eq!(model_parts[0]["functionCall"]["name"], json!("file_write"));
        let user_parts = &contents[2]["parts"];
        assert_eq!(user_parts[0]["functionResponse"]["id"], json!("call_0"));
        assert_eq!(user_parts[0]["functionResponse"]["name"], json!("file_write"));
    }

    #[test]
    fn stream_accum_emits_tool_calls_and_usage_at_finish() {
        use crate::providers::{SseEvent, StreamAccumulator, StreamEvent};
        let mut accum = AntigravityStreamAccum::new();
        let chunk = json!({
            "response": {
                "candidates": [{
                    "content": { "parts": [
                        { "text": "De em tra cuu. " },
                        { "functionCall": { "name": "web_search", "args": { "query": "boom" } },
                          "thoughtSignature": "sig-123" }
                    ] }
                }],
                "usageMetadata": { "promptTokenCount": 11, "candidatesTokenCount": 7 }
            }
        });
        accum.feed(&SseEvent {
            event: String::new(),
            data: chunk.to_string(),
        });
        accum.finish();
        let mut events = Vec::new();
        while let Some(item) = accum.pop() {
            events.push(item.unwrap());
        }
        // token, then tool_calls, then done-with-usage
        assert_eq!(events.len(), 3, "events: {events:?}");
        assert!(matches!(
            StreamEvent::from_json(&events[0]),
            Err(_) // legacy {"token": ...} shape, by design
        ));
        match StreamEvent::from_json(&events[1]).unwrap() {
            StreamEvent::ToolCalls { calls } => {
                assert_eq!(calls.len(), 1);
                assert_eq!(calls[0].name, "web_search");
                assert_eq!(calls[0].arguments["query"], "boom");
                assert_eq!(calls[0].thought_signature.as_deref(), Some("sig-123"));
            }
            other => panic!("expected tool calls, got {other:?}"),
        }
        match StreamEvent::from_json(&events[2]).unwrap() {
            StreamEvent::Done { usage, .. } => {
                let u = usage.expect("usage carried through");
                assert_eq!(u.input_tokens, 11);
                assert_eq!(u.output_tokens, 7);
            }
            other => panic!("expected done, got {other:?}"),
        }
    }

    #[test]
    fn stream_accum_text_only_finish_still_carries_usage() {
        // Twin of the tool-call finish test above, for a TEXT-only
        // response: the usage collected from usageMetadata must ride
        // the terminal Done event instead of being dropped with the
        // legacy `{ "done": true }` shape (group-diet measurement,
        // 2026-11-15: text-final steps recorded no usage at all).
        use crate::providers::{SseEvent, StreamAccumulator, StreamEvent};
        let mut accum = AntigravityStreamAccum::new();
        let chunk = json!({
            "response": {
                "candidates": [{
                    "content": { "parts": [
                        { "text": "12! = 479001600." }
                    ] }
                }],
                "usageMetadata": {
                    "promptTokenCount": 16096,
                    "candidatesTokenCount": 33,
                    "cachedContentTokenCount": 4000
                }
            }
        });
        accum.feed(&SseEvent {
            event: String::new(),
            data: chunk.to_string(),
        });
        accum.finish();
        let mut events = Vec::new();
        while let Some(item) = accum.pop() {
            events.push(item.unwrap());
        }
        // token, then done-with-usage (no tool-calls event)
        assert_eq!(events.len(), 2, "events: {events:?}");
        match StreamEvent::from_json(&events[1]).unwrap() {
            StreamEvent::Done { usage, .. } => {
                let u = usage.expect("usage carried through on text finish");
                assert_eq!(u.input_tokens, 16096);
                assert_eq!(u.output_tokens, 33);
                assert_eq!(u.cache_read_tokens, 4000);
            }
            other => panic!("expected done, got {other:?}"),
        }
    }

    #[test]
    fn stream_accum_text_only_finish_without_metadata_reports_none() {
        // No usageMetadata in any chunk → Done carries `usage: None`:
        // the fix must never fabricate a count the provider withheld.
        use crate::providers::{SseEvent, StreamAccumulator, StreamEvent};
        let mut accum = AntigravityStreamAccum::new();
        let chunk = json!({
            "response": {
                "candidates": [{
                    "content": { "parts": [ { "text": "hi" } ] }
                }]
            }
        });
        accum.feed(&SseEvent {
            event: String::new(),
            data: chunk.to_string(),
        });
        accum.finish();
        let mut events = Vec::new();
        while let Some(item) = accum.pop() {
            events.push(item.unwrap());
        }
        match StreamEvent::from_json(events.last().unwrap()).unwrap() {
            StreamEvent::Done { usage, .. } => {
                assert!(usage.is_none(), "usage must stay None, got {usage:?}")
            }
            other => panic!("expected done, got {other:?}"),
        }
    }

    // -- H5 twin: refresh single-flight + conservative clear --------

    struct AgTestHome {
        _lock: tokio::sync::MutexGuard<'static, ()>,
        _dir: tempfile::TempDir,
        old: Option<String>,
    }

    impl AgTestHome {
        async fn new() -> Self {
            let lock = crate::connectors::TEST_ENV_LOCK.lock().await;
            let dir = tempfile::tempdir().unwrap();
            let old = std::env::var("BOOM_HOME").ok();
            std::env::set_var("BOOM_HOME", dir.path());
            Self {
                _lock: lock,
                _dir: dir,
                old,
            }
        }
    }

    impl Drop for AgTestHome {
        fn drop(&mut self) {
            match self.old.take() {
                Some(v) => std::env::set_var("BOOM_HOME", v),
                None => std::env::remove_var("BOOM_HOME"),
            }
        }
    }

    /// Rotating token endpoint (same contract as the oauth_tests
    /// mock): only the current refresh token succeeds, success
    /// rotates it, stale presentations 400. Responses delayed ~75 ms
    /// so racing callers overlap.
    async fn spawn_rotating_token_server(
        current: std::sync::Arc<std::sync::Mutex<String>>,
    ) -> (String, std::sync::Arc<std::sync::Mutex<usize>>, tokio::task::JoinHandle<()>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let count = std::sync::Arc::new(std::sync::Mutex::new(0usize));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let count_task = count.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let current = current.clone();
                let count = count_task.clone();
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 4096];
                    let (header_end, content_length) = loop {
                        let Ok(n) = socket.read(&mut tmp).await else { return };
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            let head = String::from_utf8_lossy(&buf[..pos]).to_string();
                            let len = head
                                .lines()
                                .find_map(|l| {
                                    let (k, v) = l.split_once(':')?;
                                    k.trim()
                                        .eq_ignore_ascii_case("content-length")
                                        .then(|| v.trim().parse::<usize>().unwrap_or(0))
                                })
                                .unwrap_or(0);
                            break (pos + 4, len);
                        }
                    };
                    while buf.len() < header_end + content_length {
                        let Ok(n) = socket.read(&mut tmp).await else { return };
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                    }
                    let body = String::from_utf8_lossy(
                        &buf[header_end..(header_end + content_length).min(buf.len())],
                    )
                    .to_string();
                    *count.lock().unwrap() += 1;
                    tokio::time::sleep(std::time::Duration::from_millis(75)).await;
                    let presented = body
                        .split('&')
                        .find_map(|pair| {
                            let (k, v) = pair.split_once('=')?;
                            (k == "refresh_token").then(|| v.to_string())
                        })
                        .unwrap_or_default();
                    let (status, payload) = {
                        let mut cur = current.lock().unwrap();
                        if presented == *cur {
                            *cur = "rotated-refresh".to_string();
                            (
                                200,
                                json!({
                                    "access_token": "new-access",
                                    "expires_in": 3600,
                                    "refresh_token": "rotated-refresh"
                                }),
                            )
                        } else {
                            (400, json!({ "error": "invalid_grant" }))
                        }
                    };
                    let body_str = payload.to_string();
                    let reason = if status == 200 { "OK" } else { "Bad Request" };
                    let resp = format!(
                        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body_str}",
                        body_str.len()
                    );
                    let _ = socket.write_all(resp.as_bytes()).await;
                    let _ = socket.shutdown().await;
                });
            }
        });
        (format!("http://{addr}/token"), count, task)
    }

    /// Static JSON endpoint for the exchange/userinfo tests: reads
    /// one request (headers + Content-Length body, if any) per
    /// connection and always answers with (status, payload).
    async fn spawn_static_json_server(
        status: u16,
        payload: Value,
    ) -> (String, tokio::task::JoinHandle<()>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let payload = payload.clone();
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 4096];
                    let (header_end, content_length) = loop {
                        let Ok(n) = socket.read(&mut tmp).await else { return };
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            let head = String::from_utf8_lossy(&buf[..pos]).to_string();
                            let len = head
                                .lines()
                                .find_map(|l| {
                                    let (k, v) = l.split_once(':')?;
                                    k.trim()
                                        .eq_ignore_ascii_case("content-length")
                                        .then(|| v.trim().parse::<usize>().unwrap_or(0))
                                })
                                .unwrap_or(0);
                            break (pos + 4, len);
                        }
                    };
                    while buf.len() < header_end + content_length {
                        let Ok(n) = socket.read(&mut tmp).await else { return };
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                    }
                    let body_str = payload.to_string();
                    let reason = if status == 200 { "OK" } else { "Internal Server Error" };
                    let resp = format!(
                        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body_str}",
                        body_str.len()
                    );
                    let _ = socket.write_all(resp.as_bytes()).await;
                    let _ = socket.shutdown().await;
                });
            }
        });
        (format!("http://{addr}/"), task)
    }

    #[tokio::test]
    async fn exchange_stores_userinfo_email() {
        let _home = AgTestHome::new().await;
        let (token_url, token_server) = spawn_static_json_server(
            200,
            json!({
                "access_token": "ag-access",
                "refresh_token": "ag-refresh",
                "expires_in": 3600
            }),
        )
        .await;
        let (userinfo_url, userinfo_server) =
            spawn_static_json_server(200, json!({ "email": "ag@example.com" })).await;
        let tokens = exchange_code_at("auth-code", 54321, None, &token_url, &userinfo_url)
            .await
            .expect("exchange must succeed");
        assert_eq!(tokens.email, "ag@example.com");
        let saved = AntigravityTokens::load().expect("saved record");
        assert_eq!(saved.email, "ag@example.com");
        assert_eq!(saved.access_token, "ag-access");
        token_server.abort();
        userinfo_server.abort();
    }

    #[tokio::test]
    async fn exchange_userinfo_failure_still_succeeds_with_empty_email() {
        let _home = AgTestHome::new().await;
        let (token_url, token_server) = spawn_static_json_server(
            200,
            json!({
                "access_token": "ag-access",
                "refresh_token": "ag-refresh",
                "expires_in": 3600
            }),
        )
        .await;
        let (userinfo_url, userinfo_server) =
            spawn_static_json_server(500, json!({ "error": "boom" })).await;
        let tokens = exchange_code_at("auth-code", 54321, None, &token_url, &userinfo_url)
            .await
            .expect("exchange must succeed despite userinfo 500");
        assert_eq!(tokens.email, "");
        let saved = AntigravityTokens::load().expect("saved record");
        assert_eq!(saved.email, "");
        assert_eq!(saved.refresh_token, "ag-refresh");
        token_server.abort();
        userinfo_server.abort();
    }

    #[tokio::test]
    async fn concurrent_valid_access_refreshes_exactly_once_and_keeps_credentials() {
        let _home = AgTestHome::new().await;
        AntigravityTokens {
            refresh_token: "old-refresh".to_string(),
            access_token: "old-access".to_string(),
            expires_at: 0,
            email: String::new(),
            project_id: "proj-1".to_string(),
        }
        .save()
        .unwrap();
        let current = std::sync::Arc::new(std::sync::Mutex::new("old-refresh".to_string()));
        let (url, count, server) = spawn_rotating_token_server(current).await;
        let (r1, r2) = tokio::join!(valid_access_at(&url), valid_access_at(&url));
        assert_eq!(r1.unwrap(), ("new-access".to_string(), "proj-1".to_string()));
        assert_eq!(r2.unwrap(), ("new-access".to_string(), "proj-1".to_string()));
        assert_eq!(
            *count.lock().unwrap(),
            1,
            "single-flight: exactly one refresh for two concurrent callers"
        );
        let saved = AntigravityTokens::load().expect("credentials must survive the race");
        assert_eq!(saved.refresh_token, "rotated-refresh");
        assert_eq!(saved.access_token, "new-access");
        server.abort();
    }

    #[test]
    fn ag_clear_guard_only_clears_when_disk_still_matches_presented_token() {
        let mut disk = AntigravityTokens {
            refresh_token: "old-refresh".to_string(),
            ..Default::default()
        };
        assert!(should_clear_on_refresh_failure("old-refresh", Some(&disk)));
        disk.refresh_token = "rotated-refresh".to_string();
        assert!(!should_clear_on_refresh_failure("old-refresh", Some(&disk)));
        assert!(!should_clear_on_refresh_failure("old-refresh", None));
    }
}

#[cfg(all(test, unix))]
mod data_integrity_tests {
    use super::*;

    /// Bughunt 2026-11-05 lane 4: the Antigravity refresh token file
    /// must be written atomically (tmp+rename) at 0600, not by a
    /// truncate-write that a crash can tear.
    #[cfg(unix)]
    #[tokio::test]
    async fn token_save_is_atomic_and_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let old = std::env::var("BOOM_HOME").ok();
        std::env::set_var("BOOM_HOME", dir.path());
        let victim = dir.path().join("victim.json");
        std::fs::write(&victim, "ORIGINAL").unwrap();
        let target = dir.path().join("antigravity.json");
        std::os::unix::fs::symlink(&victim, &target).unwrap();
        let toks = AntigravityTokens {
            refresh_token: "<redacted>".to_string(),
            ..Default::default()
        };
        toks.save().expect("save tokens");
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "ORIGINAL");
        assert!(!target.is_symlink());
        let mode = std::fs::metadata(&target).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        match old {
            Some(v) => std::env::set_var("BOOM_HOME", v),
            None => std::env::remove_var("BOOM_HOME"),
        }
    }
}
