//! Google Calendar connector for dias-core.
//!
//! **Destination:** `braining/dias-core/src/connectors/gcalendar.rs`
//! (module `crate::connectors::gcalendar`).
//!
//! Implements the shared [`Connector`] trait (OAuth2 authorization-code flow):
//!
//! * [`GCalendarConnector::connect_url`] builds the Google consent URL.
//!   The operator opens it in a browser; Google redirects to
//!   `http://localhost:18080/api/connectors/gcalendar/callback?code=…&state=…`.
//! * [`GCalendarConnector::exchange_code`] trades the `code` for tokens and
//!   persists them to `$DIAS_HOME/connectors/gcalendar.json` (0600).
//! * Access tokens are refreshed automatically — proactively when
//!   `expires_at` is near, and reactively on a `401` from the API.
//!
//! ## Assumptions about the host crate
//!
//! The coordinator's `crate::connectors` module must provide:
//!
//! ```rust,ignore
//! #[derive(Clone, Serialize, Deserialize)]
//! pub struct ConnectorToken {
//!     pub access_token: String,
//!     pub refresh_token: Option<String>,
//!     pub expires_at: Option<i64>,      // unix seconds
//!     pub extra: serde_json::Value,     // e.g. {"client_id":..,"client_secret":..}
//! }
//! pub fn load_token(id: &str) -> Option<ConnectorToken>;            // $DIAS_HOME/connectors/<id>.json
//! pub fn save_token(id: &str, tok: &ConnectorToken) -> Result<(), String>; // atomic 0600 write
//! pub fn delete_token(id: &str) -> Result<(), String>;
//! #[async_trait] pub trait Connector: Send + Sync { /* per the shared contract */ }
//! ```
//!
//! Tools registered: `gcalendar_list`, `gcalendar_create` (toolset `"gcalendar"`).
//!
//! Security: tokens are never logged, never embedded in error strings, and
//! never appear in `Debug` output (see the manual [`fmt::Debug`] impl).

use std::fmt;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use serde_json::Value;

use super::{load_oauth_client, Connector, ConnectorToken, delete_token, load_token, save_token};
use crate::tools::{opt_str, opt_u64, req_str, schema_of, Tool, ToolError, ToolRegistry};

/// Stable connector id (also the token file name: `gcalendar.json`).
pub const CONNECTOR_ID: &str = "gcalendar";

const AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const API_BASE: &str = "https://www.googleapis.com/calendar/v3";
const REDIRECT_URI: &str = "http://localhost:18080/api/connectors/gcalendar/callback";
const SCOPES: &str = "https://www.googleapis.com/auth/calendar.readonly https://www.googleapis.com/auth/calendar.events";
const REQUEST_TIMEOUT_SECS: u64 = 30;
/// Seconds of clock skew tolerated before treating a token as expired.
const EXPIRY_SKEW_SECS: i64 = 60;

const NOT_CONNECTED_MSG: &str =
    "google calendar is not connected — open Settings → Connectors to connect";

// ---------------------------------------------------------------------------
// Pure helpers (unit-testable, no I/O)
// ---------------------------------------------------------------------------

fn utc_now() -> i64 {
    Utc::now().timestamp()
}

/// True when the token should be refreshed before use.
pub(crate) fn token_expired(tok: &ConnectorToken, now: i64) -> bool {
    match tok.expires_at {
        Some(exp) => exp <= now + EXPIRY_SKEW_SECS,
        None => false,
    }
}

/// Percent-encode one `application/x-www-form-urlencoded` component.
fn pct_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Build a `application/x-www-form-urlencoded` body from key/value pairs.
pub(crate) fn form_encode(pairs: &[(&str, &str)]) -> String {
    pairs
        .iter()
        .map(|(k, v)| format!("{}={}", pct_encode(k), pct_encode(v)))
        .collect::<Vec<_>>()
        .join("&")
}

/// Build the Google OAuth2 consent URL. Pure: easy to test the exact shape.
pub(crate) fn build_auth_url(client_id: &str, state: &str) -> String {
    build_auth_url_with_redirect(client_id, state, REDIRECT_URI)
}

/// Variant with an explicit redirect URI (one-click browser flow).
pub(crate) fn build_auth_url_with_redirect(
    client_id: &str,
    state: &str,
    redirect_uri: &str,
) -> String {
    let mut url = reqwest::Url::parse(AUTH_URL).expect("hardcoded auth URL must parse");
    url.query_pairs_mut()
        .append_pair("client_id", client_id)
        .append_pair("redirect_uri", redirect_uri)
        .append_pair("response_type", "code")
        .append_pair("scope", SCOPES)
        .append_pair("access_type", "offline")
        .append_pair("prompt", "consent")
        .append_pair("state", state);
    url.to_string()
}

/// Human-readable error from a failed token-endpoint call.
/// Never includes tokens — only the status and Google's error detail.
fn token_endpoint_error(status: u16, data: &Value) -> String {
    let detail = match data.get("error") {
        Some(Value::String(s)) => {
            let desc = data
                .get("error_description")
                .and_then(Value::as_str)
                .unwrap_or("");
            if desc.is_empty() {
                s.clone()
            } else {
                format!("{s}: {desc}")
            }
        }
        Some(obj) => obj
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        None => String::new(),
    };
    let detail: String = detail.chars().take(300).collect();
    format!(
        "google token request failed (HTTP {status}): {}",
        if detail.is_empty() {
            "no detail"
        } else {
            &detail
        }
    )
}

/// Human-readable error from a failed Calendar API call.
fn api_error(status: u16, data: &Value) -> ToolError {
    let msg = data
        .get("error")
        .and_then(|e| e.get("message"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let msg: String = msg.chars().take(300).collect();
    ToolError::Http(format!(
        "google calendar api error {status}: {}",
        if msg.is_empty() { "no detail" } else { &msg }
    ))
}

/// Normalize one Calendar API event into `{id, summary, start, end,
/// location?, description?}`. `start`/`end` prefer `dateTime`, falling back
/// to `date` for all-day events.
pub(crate) fn parse_event(item: &Value) -> Value {
    fn field<'a>(item: &'a Value, key: &str) -> &'a str {
        item.get(key).and_then(Value::as_str).unwrap_or("")
    }
    fn when<'a>(item: &'a Value, key: &str) -> &'a str {
        item.get(key)
            .and_then(|w| w.get("dateTime").or_else(|| w.get("date")))
            .and_then(Value::as_str)
            .unwrap_or("")
    }
    let mut obj = serde_json::json!({
        "id": field(item, "id"),
        "summary": field(item, "summary"),
        "start": when(item, "start"),
        "end": when(item, "end"),
    });
    let location = field(item, "location");
    if !location.is_empty() {
        obj["location"] = Value::String(location.to_string());
    }
    let description = field(item, "description");
    if !description.is_empty() {
        obj["description"] = Value::String(description.to_string());
    }
    obj
}

fn validate_rfc3339(value: &str, arg: &str) -> Result<(), ToolError> {
    chrono::DateTime::parse_from_rfc3339(value).map_err(|_| {
        ToolError::InvalidArgs(format!(
            "'{arg}' must be RFC3339, e.g. 2026-10-17T10:00:00+07:00 (got '{value}')"
        ))
    })?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Connector
// ---------------------------------------------------------------------------

struct Inner {
    /// In-memory token cache; the disk file (`gcalendar.json`) is the source
    /// of truth and is re-read when the cache is empty.
    token: RwLock<Option<ConnectorToken>>,
    api_base: String,
    token_url: String,
    client: reqwest::Client,
}

/// One completed HTTP round-trip.
struct HttpResp {
    status: u16,
    body: String,
}

/// Google Calendar connector (OAuth2).
///
/// `Clone` shares the same underlying state (token cache, endpoints) via
/// `Arc`, so tools registered through [`Connector::register_tools`] (which
/// only gets `&self`) keep working after the original handle is dropped.
#[derive(Clone)]
pub struct GCalendarConnector {
    inner: Arc<Inner>,
}

impl GCalendarConnector {
    /// Production constructor: real Google endpoints.
    pub fn new() -> Self {
        Self::with_endpoints_inner(API_BASE, TOKEN_URL)
    }

    fn with_endpoints_inner(api_base: &str, token_url: &str) -> Self {
        let client = reqwest::Client::builder()
            .user_agent("dias-core-connectors/0.1 (+https://github.com/TheOwlOps/Dias)")
            .build()
            .expect("reqwest client must build");
        Self {
            inner: Arc::new(Inner {
                token: RwLock::new(None),
                api_base: api_base.trim_end_matches('/').to_string(),
                token_url: token_url.to_string(),
                client,
            }),
        }
    }

    /// Test-only constructor: point the connector at a mock HTTP server.
    #[cfg(test)]
    pub fn with_endpoints(api_base: &str, token_url: &str) -> Self {
        Self::with_endpoints_inner(api_base, token_url)
    }

    // -- token plumbing ----------------------------------------------------

    fn set_cached(&self, tok: Option<ConnectorToken>) {
        *self.inner.token.write().unwrap() = tok;
    }

    /// Cached token if present, otherwise load from the 0600 token file.
    fn load_token_cached(&self) -> Option<ConnectorToken> {
        if let Some(tok) = self.inner.token.read().unwrap().clone() {
            return Some(tok);
        }
        let tok = load_token(CONNECTOR_ID);
        *self.inner.token.write().unwrap() = tok.clone();
        tok
    }

    fn cached_refresh_token(&self) -> Option<String> {
        self.load_token_cached()
            .and_then(|t| t.refresh_token)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    fn require_connected(&self) -> Result<(), ToolError> {
        match self.load_token_cached() {
            Some(t) if !t.access_token.trim().is_empty() => Ok(()),
            _ => Err(ToolError::Other(NOT_CONNECTED_MSG.to_string())),
        }
    }

    /// OAuth client credentials: env first, then the `extra` object of the
    /// stored token file (lets the Settings UI persist them without env).
    fn client_credentials(&self) -> Result<(String, String), String> {
        let env_id = std::env::var("DIAS_GOOGLE_CLIENT_ID")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let env_secret = std::env::var("DIAS_GOOGLE_CLIENT_SECRET")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        if let (Some(id), Some(secret)) = (env_id, env_secret) {
            return Ok((id, secret));
        }
        // UI-saved OAuth client credentials (Settings → Connectors → Google login).
        if let Some((cid, csec)) = load_oauth_client(CONNECTOR_ID) {
            return Ok((cid, csec));
        }
        if let Some(tok) = self.load_token_cached() {
            let file_id = tok
                .extra
                .get("client_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let file_secret = tok
                .extra
                .get("client_secret")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let (Some(id), Some(secret)) = (file_id, file_secret) {
                return Ok((id.to_string(), secret.to_string()));
            }
        }
        Err("DIAS_GOOGLE_CLIENT_ID / DIAS_GOOGLE_CLIENT_SECRET are not set \
             (and no client_id/client_secret in the stored connector config) — \
             set them before connecting"
            .to_string())
    }

    /// Build a [`ConnectorToken`] from a token-endpoint JSON response,
    /// preserving the previous refresh token and `extra` when the response
    /// omits them (Google only returns `refresh_token` on first consent).
    fn build_token_from_response(&self, data: &Value) -> Result<ConnectorToken, String> {
        let access = data
            .get("access_token")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "token endpoint response did not contain an access_token".to_string())?;
        let old = self.load_token_cached();
        let refresh = data
            .get("refresh_token")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| old.as_ref().and_then(|t| t.refresh_token.clone()));
        let expires_at = data
            .get("expires_in")
            .and_then(Value::as_i64)
            .map(|s| utc_now() + s)
            .or_else(|| old.as_ref().and_then(|t| t.expires_at));
        let extra = old
            .as_ref()
            .map(|t| t.extra.clone())
            .filter(|v| !v.is_null())
            .unwrap_or_else(|| serde_json::json!({}));
        Ok(ConnectorToken {
            access_token: access.to_string(),
            refresh_token: refresh,
            expires_at,
            extra,
        })
    }

    // -- HTTP ---------------------------------------------------------------

    /// POST a form body to the token endpoint (30s timeout). Used by both
    /// the authorization-code exchange and refreshes.
    async fn post_token_form(&self, form: &str) -> Result<HttpResp, String> {
        let resp = tokio::time::timeout(
            Duration::from_secs(REQUEST_TIMEOUT_SECS),
            self.inner
                .client
                .post(self.inner.token_url.as_str())
                .header("content-type", "application/x-www-form-urlencoded")
                .body(form.to_string())
                .send(),
        )
        .await
        .map_err(|_| {
            format!("google token request timed out after {REQUEST_TIMEOUT_SECS}s")
        })?
        .map_err(|e| format!("google token request failed: {e}"))?;
        let status = resp.status().as_u16();
        let body = resp
            .text()
            .await
            .map_err(|e| format!("failed reading token response: {e}"))?;
        Ok(HttpResp { status, body })
    }

    /// Exchange a refresh token for a new access token, persist it, and
    /// update the cache. Returns the fresh token.
    async fn refresh_access_token(&self, refresh_token: &str) -> Result<ConnectorToken, String> {
        let (client_id, client_secret) = self.client_credentials()?;
        let form = form_encode(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
            ("client_id", &client_id),
            ("client_secret", &client_secret),
        ]);
        let resp = self.post_token_form(&form).await?;
        let data: Value = serde_json::from_str(&resp.body)
            .map_err(|_| format!("token endpoint returned non-JSON (HTTP {})", resp.status))?;
        if resp.status >= 400 {
            return Err(token_endpoint_error(resp.status, &data));
        }
        let tok = self.build_token_from_response(&data)?;
        save_token(CONNECTOR_ID, &tok)?;
        self.set_cached(Some(tok.clone()));
        Ok(tok)
    }

    /// A usable access token: refresh proactively when expired.
    async fn valid_access_token(&self) -> Result<String, String> {
        let tok = self
            .load_token_cached()
            .filter(|t| !t.access_token.trim().is_empty())
            .ok_or_else(|| NOT_CONNECTED_MSG.to_string())?;
        if token_expired(&tok, utc_now()) {
            let rt = tok
                .refresh_token
                .clone()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    "google calendar token expired and no refresh token is stored — \
                     reconnect the connector (Settings → Connectors)"
                        .to_string()
                })?;
            return Ok(self.refresh_access_token(&rt).await?.access_token);
        }
        Ok(tok.access_token)
    }

    fn api_url(&self, path: &str, query: &[(&str, String)]) -> String {
        let mut url = reqwest::Url::parse(&format!("{}{}", self.inner.api_base, path))
            .expect("api base URL must parse");
        {
            let mut qp = url.query_pairs_mut();
            for (k, v) in query {
                qp.append_pair(k, v);
            }
        }
        url.to_string()
    }

    async fn send_api(
        &self,
        method: &str,
        url: &str,
        bearer: &str,
        body: Option<Vec<u8>>,
    ) -> Result<HttpResp, ToolError> {
        let mut req = match method {
            "POST" => self.inner.client.post(url),
            _ => self.inner.client.get(url),
        }
        .bearer_auth(bearer);
        if let Some(b) = body {
            req = req
                .header("content-type", "application/json")
                .body(b);
        }
        let resp = tokio::time::timeout(Duration::from_secs(REQUEST_TIMEOUT_SECS), req.send())
            .await
            .map_err(|_| ToolError::Timeout(REQUEST_TIMEOUT_SECS))?
            .map_err(|e| ToolError::Http(format!("request failed: {e}")))?;
        let status = resp.status().as_u16();
        let text = resp
            .text()
            .await
            .map_err(|e| ToolError::Http(format!("failed reading response: {e}")))?;
        Ok(HttpResp { status, body: text })
    }

    /// One Calendar API call with a 30s timeout.
    ///
    /// On `401` the access token is refreshed once (when a refresh token is
    /// stored) and the request is retried — this covers tokens that look
    /// valid but were revoked server-side.
    async fn api_request(
        &self,
        method: &str,
        path: &str,
        query: &[(&str, String)],
        body: Option<Value>,
    ) -> Result<Value, ToolError> {
        let mut bearer = self.valid_access_token().await.map_err(ToolError::Other)?;
        let url = self.api_url(path, query);
        for attempt in 0..2u8 {
            let body_bytes = match &body {
                Some(b) => Some(serde_json::to_vec(b).map_err(|e| {
                    ToolError::Other(format!("cannot serialize request body: {e}"))
                })?),
                None => None,
            };
            let resp = self.send_api(method, &url, &bearer, body_bytes).await?;
            if resp.status == 401 && attempt == 0 {
                let rt = self.cached_refresh_token().ok_or_else(|| {
                    ToolError::Other(
                        "google calendar rejected the access token (401) and no refresh \
                         token is stored — reconnect the connector (Settings → Connectors)"
                            .to_string(),
                    )
                })?;
                bearer = self
                    .refresh_access_token(&rt)
                    .await
                    .map(|t| t.access_token)
                    .map_err(ToolError::Other)?;
                continue;
            }
            let data: Value = serde_json::from_str(&resp.body).map_err(|_| {
                ToolError::Http(format!(
                    "google calendar returned non-JSON (HTTP {})",
                    resp.status
                ))
            })?;
            if !(200..300).contains(&resp.status) {
                return Err(api_error(resp.status, &data));
            }
            return Ok(data);
        }
        unreachable!("retry loop always returns on the first two attempts")
    }
}

impl Default for GCalendarConnector {
    fn default() -> Self {
        Self::new()
    }
}

/// Debug never prints tokens — only the connector id and whether the
/// in-memory cache currently holds a (non-empty) access token.
impl fmt::Debug for GCalendarConnector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let cached = self
            .inner
            .token
            .read()
            .map(|g| {
                g.as_ref()
                    .map(|t| !t.access_token.is_empty())
                    .unwrap_or(false)
            })
            .unwrap_or(false);
        f.debug_struct("GCalendarConnector")
            .field("id", &CONNECTOR_ID)
            .field("connected_cached", &cached)
            .finish()
    }
}

// ---------------------------------------------------------------------------
// Connector trait
// ---------------------------------------------------------------------------

#[async_trait]
impl Connector for GCalendarConnector {
    fn id(&self) -> &'static str {
        CONNECTOR_ID
    }

    fn name(&self) -> &'static str {
        "Google Calendar"
    }

    fn description(&self) -> &'static str {
        "Google Calendar: list upcoming events and create events on the primary calendar (OAuth2)."
    }

    fn auth_kind(&self) -> &'static str {
        "oauth2"
    }

    fn is_connected(&self) -> bool {
        match self.load_token_cached() {
            Some(t) if !t.access_token.trim().is_empty() => {
                // Expired-but-refreshable still counts as connected: the
                // next call will refresh transparently.
                !token_expired(&t, utc_now())
                    || t.refresh_token
                        .as_deref()
                        .map(|s| !s.trim().is_empty())
                        .unwrap_or(false)
            }
            _ => false,
        }
    }

    fn connect_url(&self) -> Result<String, String> {
        let (client_id, _) = self.client_credentials()?;
        let state = uuid::Uuid::new_v4().to_string();
        Ok(build_auth_url(&client_id, &state))
    }

    fn oauth_authorize_url(&self, redirect_uri: &str, state: &str) -> Result<String, String> {
        let (client_id, _) = self.client_credentials().map_err(|_| {
            "Google OAuth client is not configured: enter your Client ID and Client Secret \
             in the connector settings first (Google Cloud → OAuth 2.0 client)"
                .to_string()
        })?;
        // `state` is a server-minted single-use CSRF token (see
        // `crate::server::oauth_state`); the callback verifies it before
        // exchanging the code. (The manual `connect_url` flow keeps its own
        // opaque state — it never reaches a server-side callback.)
        Ok(build_auth_url_with_redirect(
            &client_id,
            state,
            redirect_uri,
        ))
    }

    async fn exchange_code(&mut self, code: &str) -> Result<(), String> {
        self.exchange_code_with_redirect(code, REDIRECT_URI).await
    }

    async fn exchange_code_with_redirect(
        &mut self,
        code: &str,
        redirect_uri: &str,
    ) -> Result<(), String> {
        let code = code.trim();
        if code.is_empty() {
            return Err("authorization code is empty".to_string());
        }
        let (client_id, client_secret) = self.client_credentials()?;
        let form = form_encode(&[
            ("code", code),
            ("client_id", &client_id),
            ("client_secret", &client_secret),
            ("redirect_uri", redirect_uri),
            ("grant_type", "authorization_code"),
        ]);
        let resp = self.post_token_form(&form).await?;
        let data: Value = serde_json::from_str(&resp.body)
            .map_err(|_| format!("token endpoint returned non-JSON (HTTP {})", resp.status))?;
        if resp.status >= 400 {
            return Err(token_endpoint_error(resp.status, &data));
        }
        let tok = self.build_token_from_response(&data)?;
        save_token(CONNECTOR_ID, &tok)?;
        self.set_cached(Some(tok));
        Ok(())
    }

    fn disconnect(&mut self) -> Result<(), String> {
        delete_token(CONNECTOR_ID)?;
        self.set_cached(None);
        Ok(())
    }

    fn register_tools(&self, reg: &mut ToolRegistry) {
        // `self.clone()` shares state via Arc, so the tools stay usable even
        // if the original connector handle is dropped.
        reg.register("gcalendar", GCalendarListTool { conn: self.clone() });
        reg.register("gcalendar", GCalendarCreateTool { conn: self.clone() });
    }
}

// ---------------------------------------------------------------------------
// Tools
// ---------------------------------------------------------------------------

/// `gcalendar_list` — list events on the primary calendar.
pub struct GCalendarListTool {
    conn: GCalendarConnector,
}

#[async_trait]
impl Tool for GCalendarListTool {
    fn name(&self) -> &str {
        "gcalendar_list"
    }

    fn description(&self) -> &str {
        "List events from the primary Google Calendar in a time window. \
         Returns id, summary, start, end per event (plus location/description when set)."
    }

    fn schema(&self) -> Value {
        schema_of(
            &[
                (
                    "time_min",
                    "string",
                    "Window start, RFC3339 (default: now), e.g. 2026-10-17T10:00:00+07:00",
                ),
                (
                    "time_max",
                    "string",
                    "Window end, RFC3339 (optional).",
                ),
                (
                    "max_results",
                    "integer",
                    "Max events to return, 1-100 (default 20).",
                ),
                (
                    "query",
                    "string",
                    "Free-text search across event fields (optional).",
                ),
            ],
            &[],
        )
    }

    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        self.conn.require_connected()?;

        let time_min = args
            .get("time_min")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
        validate_rfc3339(&time_min, "time_min")?;

        let max_results = opt_u64(&args, "max_results", 20).clamp(1, 100);

        let mut query: Vec<(&str, String)> = vec![
            ("timeMin", time_min),
            ("maxResults", max_results.to_string()),
            ("singleEvents", "true".to_string()),
            ("orderBy", "startTime".to_string()),
        ];
        if let Some(time_max) = args
            .get("time_max")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            validate_rfc3339(time_max, "time_max")?;
            query.push(("timeMax", time_max.to_string()));
        }
        if let Some(q) = args
            .get("query")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            query.push(("q", q.to_string()));
        }

        let data = self
            .conn
            .api_request("GET", "/calendars/primary/events", &query, None)
            .await?;
        let items = data
            .get("items")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let events: Vec<Value> = items.iter().map(parse_event).collect();
        Ok(serde_json::json!({ "events": events, "count": events.len() }))
    }
}

/// `gcalendar_create` — create an event on the primary calendar.
pub struct GCalendarCreateTool {
    conn: GCalendarConnector,
}

#[async_trait]
impl Tool for GCalendarCreateTool {
    fn name(&self) -> &str {
        "gcalendar_create"
    }

    fn description(&self) -> &str {
        "Create an event on the primary Google Calendar. \
         Returns the event id and html_link."
    }

    fn schema(&self) -> Value {
        schema_of(
            &[
                ("summary", "string", "Event title."),
                (
                    "start",
                    "string",
                    "Start time, RFC3339, e.g. 2026-10-18T09:00:00+07:00.",
                ),
                (
                    "end",
                    "string",
                    "End time, RFC3339, e.g. 2026-10-18T10:00:00+07:00.",
                ),
                ("description", "string", "Event description (optional)."),
                ("location", "string", "Event location (optional)."),
            ],
            &["summary", "start", "end"],
        )
    }

    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        self.conn.require_connected()?;

        let summary = req_str(&args, "summary")?;
        let start = req_str(&args, "start")?;
        let end = req_str(&args, "end")?;
        validate_rfc3339(&start, "start")?;
        validate_rfc3339(&end, "end")?;
        let description = opt_str(&args, "description", "");
        let location = opt_str(&args, "location", "");

        let mut body = serde_json::json!({
            "summary": summary,
            "start": { "dateTime": start },
            "end": { "dateTime": end },
        });
        if !description.trim().is_empty() {
            body["description"] = Value::String(description.to_string());
        }
        if !location.trim().is_empty() {
            body["location"] = Value::String(location.to_string());
        }

        let data = self
            .conn
            .api_request("POST", "/calendars/primary/events", &[], Some(body))
            .await?;
        Ok(serde_json::json!({
            "id": data.get("id").and_then(Value::as_str).unwrap_or(""),
            "html_link": data.get("htmlLink").and_then(Value::as_str).unwrap_or(""),
        }))
    }
}

// ---------------------------------------------------------------------------
// Tests (all offline: no Google network access)
// ---------------------------------------------------------------------------


#[cfg(test)]
#[path = "gcalendar_tests.rs"]
mod tests;
