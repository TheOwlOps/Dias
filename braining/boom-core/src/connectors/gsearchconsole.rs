//! Google Search Console connector — read-only Search Analytics + site list.
//!
//! Wraps the Search Console API (`webmasters/v3`). Auth is standard Google
//! OAuth2 (authorization-code flow with offline access), the same mechanism
//! as the Gmail connector: the user opens the URL from
//! [`Connector::connect_url`], authorizes the app in the browser, then
//! pastes the authorization `code` back into Boom (`exchange_code`).
//!
//! The token lives in `$BOOM_HOME/connectors/gsearchconsole.json` (mode
//! 0600), written atomically by the `super::` token helpers. Tokens are
//! never logged. The OAuth client is the user's own Google Cloud client
//! (`BOOM_GOOGLE_CLIENT_ID` / `BOOM_GOOGLE_CLIENT_SECRET` env vars, or the
//! UI-saved config) — exactly like Gmail/Calendar/Drive.
//!
//! Scopes (read-only — the connector can never change a property):
//!   * `https://www.googleapis.com/auth/webmasters.readonly`
//!
//! Tools:
//!   * `gsearchconsole_sites` — list the Search Console properties the
//!     account can see.
//!   * `gsearchconsole_search_analytics` — clicks / impressions / CTR /
//!     average position grouped by query (default), page, country, device,
//!     date or search appearance, for a date range; with `compare: true`
//!     it also pulls the previous equal-length period and flags rows whose
//!     clicks moved by >= 20% (the "Monday Website Check" shape).
//!
//! Search Console data covers the last 16 months and lags the live site by
//! 2–3 days; rare long-tail queries are withheld by Google for privacy, so
//! query rows never sum exactly to the property total.
//!
//! Security contract (same as every connector in `super`): tokens NEVER
//! appear in logs, error messages, or `Debug` output; every HTTP call has
//! a timeout; `exchange_code` persists the token itself via `save_token`.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use chrono::NaiveDate;
use serde_json::Value;

use super::{
    delete_token, http_client, load_oauth_client, load_token, save_token, Connector,
    ConnectorToken,
};
use crate::connectors::gmail::urlencode;
use crate::tools::{opt_bool, opt_u64, req_str, schema_of, Tool, ToolError, ToolRegistry};

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

/// Token file id under `$BOOM_HOME/connectors/`.
const CONNECTOR_ID: &str = "gsearchconsole";

const OAUTH_AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const OAUTH_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const API_BASE: &str = "https://www.googleapis.com/webmasters/v3";

/// Documented redirect URI. The code is pasted manually into `exchange_code`
/// until a local callback server exists.
const REDIRECT_URI: &str = "http://localhost:18080/api/connectors/gsearchconsole/callback";

const SCOPES: &str = "https://www.googleapis.com/auth/webmasters.readonly";

/// Every HTTP call (OAuth + Search Console API) gets this deadline.
const HTTP_TIMEOUT: Duration = Duration::from_secs(30);

/// Refresh a bit early so a call started just before expiry still succeeds.
const EXPIRY_SKEW_SECS: i64 = 60;

/// Honest-degrade message returned by every tool while not connected.
pub const NOT_CONNECTED_MSG: &str =
    "google search console is not connected — open Settings → Connectors to connect";

/// Dimensions the Search Analytics query accepts. `brandedClassification`
/// is deliberately excluded: Google only serves it for top-level properties
/// with enough volume, and it cannot be combined with a query filter.
const ALLOWED_DIMENSIONS: [&str; 6] = [
    "query",
    "page",
    "country",
    "device",
    "date",
    "searchAppearance",
];

/// Default / maximum rows a single tool call returns (the API allows up to
/// 25,000; the cap keeps one call from flooding the turn context).
const DEFAULT_ROW_LIMIT: u64 = 25;
const MAX_ROW_LIMIT: u64 = 100;

/// A row whose clicks moved by at least this much versus the previous
/// period is flagged `moved: true` in compare mode.
const MOVE_THRESHOLD_PCT: f64 = 20.0;

// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn token_expired(tok: &ConnectorToken) -> bool {
    match tok.expires_at {
        Some(exp) => now_secs() >= exp - EXPIRY_SKEW_SECS,
        None => false, // no expiry info — assume usable, the API 401 path catches it
    }
}

/// OAuth client id: env first, then the UI-saved config file, then the
/// `extra.client_id` saved in the token file from a previous exchange (lets
/// `connect_url` keep working after the env var is removed).
fn client_id() -> Option<String> {
    if let Ok(v) = std::env::var("BOOM_GOOGLE_CLIENT_ID") {
        if !v.trim().is_empty() {
            return Some(v);
        }
    }
    if let Some((cid, _)) = load_oauth_client(CONNECTOR_ID) {
        return Some(cid);
    }
    load_token(CONNECTOR_ID)
        .and_then(|t| t.extra.get("client_id").and_then(Value::as_str).map(str::to_string))
}

fn client_secret() -> Option<String> {
    if let Ok(v) = std::env::var("BOOM_GOOGLE_CLIENT_SECRET") {
        if !v.trim().is_empty() {
            return Some(v);
        }
    }
    if let Some((_, secret)) = load_oauth_client(CONNECTOR_ID) {
        return Some(secret);
    }
    None
}

/// Pure constructor for the OAuth consent URL — easy to unit-test.
pub(crate) fn build_connect_url(client_id: &str) -> String {
    build_connect_url_with_redirect(client_id, REDIRECT_URI)
}

/// Pure constructor for the OAuth consent URL with an explicit redirect URI
/// (one-click browser flow — the redirect points back at this server).
pub(crate) fn build_connect_url_with_redirect(client_id: &str, redirect_uri: &str) -> String {
    format!(
        "{OAUTH_AUTH_URL}?client_id={}&redirect_uri={}&response_type=code&scope={}&access_type=offline&prompt=consent",
        urlencode(client_id),
        urlencode(redirect_uri),
        urlencode(SCOPES),
    )
}

fn oauth_error(body: &Value) -> String {
    let desc = body
        .get("error_description")
        .or_else(|| body.get("error"))
        .and_then(Value::as_str)
        .unwrap_or("unknown OAuth error");
    format!("Google OAuth failed: {desc}")
}

// ---------------------------------------------------------------------------
// Pure parsing / date helpers (unit-testable without network)
// ---------------------------------------------------------------------------

/// One Search Console property from `GET /webmasters/v3/sites`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Site {
    pub site_url: String,
    pub permission_level: String,
}

/// Parse the `GET /sites` response. Unknown/missing fields degrade to
/// empty strings rather than failing the whole list.
pub fn parse_sites(body: &Value) -> Vec<Site> {
    body.get("siteEntry")
        .and_then(Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .map(|e| Site {
                    site_url: e
                        .get("siteUrl")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    permission_level: e
                        .get("permissionLevel")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                })
                .filter(|s| !s.site_url.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// One row of a Search Analytics response.
#[derive(Debug, Clone, PartialEq)]
pub struct AnalyticsRow {
    pub keys: Vec<String>,
    pub clicks: f64,
    pub impressions: f64,
    pub ctr: f64,
    pub position: f64,
}

/// Parse the `rows` of a `searchAnalytics/query` response. Rows missing
/// their metrics degrade to zeros (Google always sends all four, but a
/// partial row must not fail the whole report).
pub fn parse_analytics_rows(body: &Value) -> Vec<AnalyticsRow> {
    body.get("rows")
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .map(|r| AnalyticsRow {
                    keys: r
                        .get("keys")
                        .and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .filter_map(Value::as_str)
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default(),
                    clicks: r.get("clicks").and_then(Value::as_f64).unwrap_or(0.0),
                    impressions: r
                        .get("impressions")
                        .and_then(Value::as_f64)
                        .unwrap_or(0.0),
                    ctr: r.get("ctr").and_then(Value::as_f64).unwrap_or(0.0),
                    position: r.get("position").and_then(Value::as_f64).unwrap_or(0.0),
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Percentage change from `prev` to `current`. `None` when the previous
/// value is zero (a change from nothing is not a percentage).
pub fn pct_change(current: f64, prev: f64) -> Option<f64> {
    if prev == 0.0 {
        return None;
    }
    Some((current - prev) / prev * 100.0)
}

/// Parse a `YYYY-MM-DD` date, rejecting anything else with a clear error.
pub fn parse_date(s: &str) -> Result<NaiveDate, ToolError> {
    NaiveDate::parse_from_str(s, "%Y-%m-%d").map_err(|_| {
        ToolError::InvalidArgs(format!(
            "invalid date '{s}' — use YYYY-MM-DD (e.g. 2026-11-01)"
        ))
    })
}

/// The previous period of the same length, ending the day before `start`:
/// `[start - len, start - 1 day]`. Pure date math on calendar days.
pub fn previous_period(start: NaiveDate, end: NaiveDate) -> (NaiveDate, NaiveDate) {
    let days = (end - start).num_days() + 1;
    let prev_end = start - chrono::Duration::days(1);
    let prev_start = prev_end - chrono::Duration::days(days - 1);
    (prev_start, prev_end)
}

/// Validate the requested dimensions against the API's allowlist.
pub fn validate_dimensions(dimensions: &[String]) -> Result<Vec<String>, ToolError> {
    if dimensions.is_empty() {
        return Err(ToolError::InvalidArgs(
            "dimensions must not be empty".to_string(),
        ));
    }
    if dimensions.len() > 3 {
        return Err(ToolError::InvalidArgs(
            "at most 3 dimensions per query (keeps the report readable)".to_string(),
        ));
    }
    for d in dimensions {
        if !ALLOWED_DIMENSIONS.contains(&d.as_str()) {
            return Err(ToolError::InvalidArgs(format!(
                "unsupported dimension '{d}' — use one of: {}",
                ALLOWED_DIMENSIONS.join(", ")
            )));
        }
    }
    Ok(dimensions.to_vec())
}

/// Join current-period rows with the previous period's rows on their
/// dimension keys, attaching `clicks_prev`, `impressions_prev`,
/// `clicks_change_pct` (null when the previous value is zero) and the
/// `moved` flag (|Δclicks| >= 20%). Rows only in the previous period are
/// dropped — the report is about the current period.
pub fn join_compare(current: Vec<AnalyticsRow>, prev: Vec<AnalyticsRow>) -> Vec<Value> {
    use std::collections::HashMap;
    let prev_by_key: HashMap<Vec<String>, &AnalyticsRow> =
        prev.iter().map(|r| (r.keys.clone(), r)).collect();
    current
        .into_iter()
        .map(|row| {
            let prev_row = prev_by_key.get(&row.keys);
            let clicks_prev = prev_row.map(|p| p.clicks);
            let impressions_prev = prev_row.map(|p| p.impressions);
            let change = prev_row.and_then(|p| pct_change(row.clicks, p.clicks));
            let moved = change.map(|c| c.abs() >= MOVE_THRESHOLD_PCT).unwrap_or(false);
            serde_json::json!({
                "keys": row.keys,
                "clicks": row.clicks,
                "impressions": row.impressions,
                "ctr": row.ctr,
                "position": row.position,
                "clicks_prev": clicks_prev,
                "impressions_prev": impressions_prev,
                "clicks_change_pct": change,
                "moved": moved,
            })
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Connector
// ---------------------------------------------------------------------------

/// Google Search Console connector. Holds no secret: the token is reloaded
/// from the token file on every call, so `exchange_code`/`disconnect` take
/// effect immediately. `api_base` is injectable so tests can drive a local
/// mock server.
#[derive(Clone)]
pub struct GSearchConsoleConnector {
    api_base: String,
}

impl GSearchConsoleConnector {
    /// Production constructor: real Search Console API, token from `$BOOM_HOME`.
    pub fn new() -> Self {
        Self::with_api_base(API_BASE)
    }

    /// Constructor with an explicit API base — tests drive a local mock
    /// server through this.
    pub fn with_api_base(api_base: impl Into<String>) -> Self {
        let api_base: String = api_base.into();
        Self {
            api_base: api_base.trim_end_matches('/').to_string(),
        }
    }

    fn api_base(&self) -> &str {
        &self.api_base
    }

    /// Valid access token, refreshing via the refresh token when expired.
    async fn access_token(&self) -> Result<String, ToolError> {
        let tok = load_token(CONNECTOR_ID)
            .ok_or_else(|| ToolError::Other(NOT_CONNECTED_MSG.to_string()))?;
        if token_expired(&tok) {
            return self.refresh(&tok).await;
        }
        Ok(tok.access_token.clone())
    }

    /// Exchange the stored refresh token for a new access token, persist it,
    /// and return the fresh access token.
    async fn refresh(&self, tok: &ConnectorToken) -> Result<String, ToolError> {
        let refresh_token = tok.refresh_token.clone().ok_or_else(|| {
            ToolError::Other(
                "search console access token expired and no refresh token is stored — reconnect via Settings → Connectors".to_string(),
            )
        })?;
        let cid = client_id().ok_or_else(|| {
            ToolError::Other(
                "Google OAuth client id is missing (set BOOM_GOOGLE_CLIENT_ID)".to_string(),
            )
        })?;
        // Desktop app clients have no secret (public client) — omit if empty.
        let secret = client_secret().unwrap_or_default();

        let body = if secret.is_empty() {
            format!(
                "grant_type=refresh_token&refresh_token={}&client_id={}",
                urlencode(&refresh_token),
                urlencode(&cid),
            )
        } else {
            format!(
                "grant_type=refresh_token&refresh_token={}&client_id={}&client_secret={}",
                urlencode(&refresh_token),
                urlencode(&cid),
                urlencode(&secret),
            )
        };
        let resp = http_client(HTTP_TIMEOUT)
            .post(OAUTH_TOKEN_URL)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(body)
            .send()
            .await
            .map_err(|e| ToolError::Http(format!("token refresh request failed: {e}")))?;
        let status = resp.status();
        let json: Value = resp
            .json()
            .await
            .map_err(|e| ToolError::Http(format!("token refresh: bad JSON: {e}")))?;
        if !status.is_success() {
            return Err(ToolError::Other(oauth_error(&json)));
        }
        let access = json
            .get("access_token")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::Http("token refresh: missing access_token".into()))?
            .to_string();
        let expires_at = json
            .get("expires_in")
            .and_then(Value::as_i64)
            .map(|s| now_secs() + s);
        // Google usually does not rotate refresh tokens on refresh; keep the
        // old one when the response omits it.
        let refreshed = ConnectorToken {
            access_token: access.clone(),
            refresh_token: json
                .get("refresh_token")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or(refresh_token.into()),
            expires_at,
            extra: tok.extra.clone(),
        };
        save_token(CONNECTOR_ID, &refreshed).map_err(|e| {
            ToolError::Other(format!("failed saving refreshed search console token: {e}"))
        })?;
        Ok(access)
    }

    /// GET a Search Console API URL, retrying once with a forced refresh on 401.
    async fn api_get(&self, url: &str) -> Result<Value, ToolError> {
        let token = self.access_token().await?;
        match self.get_with(&token, url).await {
            Err(ToolError::Http(ref e)) if e.contains("401") => {
                let tok = load_token(CONNECTOR_ID)
                    .ok_or_else(|| ToolError::Other(NOT_CONNECTED_MSG.to_string()))?;
                let fresh = self.refresh(&tok).await?;
                self.get_with(&fresh, url).await
            }
            other => other,
        }
    }

    async fn get_with(&self, token: &str, url: &str) -> Result<Value, ToolError> {
        let resp = http_client(HTTP_TIMEOUT)
            .get(url)
            .bearer_auth(token)
            .send()
            .await
            .map_err(|e| ToolError::Http(format!("search console request failed: {e}")))?;
        let status = resp.status();
        let json: Value = resp.json().await.map_err(|e| {
            ToolError::Http(format!("search console: bad JSON response: {e}"))
        })?;
        if status == reqwest::StatusCode::UNAUTHORIZED {
            return Err(ToolError::Http(
                "401 Unauthorized from Search Console API".into(),
            ));
        }
        if !status.is_success() {
            let msg = json
                .get("error")
                .and_then(|e| e.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("unknown Search Console API error");
            return Err(ToolError::Http(format!(
                "search console API error (HTTP {}): {msg}",
                status.as_u16()
            )));
        }
        Ok(json)
    }

    /// POST a Search Console API URL, retrying once with a forced refresh on 401.
    async fn api_post(&self, url: &str, payload: &Value) -> Result<Value, ToolError> {
        let token = self.access_token().await?;
        match self.post_with(&token, url, payload).await {
            Err(ToolError::Http(ref e)) if e.contains("401") => {
                let tok = load_token(CONNECTOR_ID)
                    .ok_or_else(|| ToolError::Other(NOT_CONNECTED_MSG.to_string()))?;
                let fresh = self.refresh(&tok).await?;
                self.post_with(&fresh, url, payload).await
            }
            other => other,
        }
    }

    async fn post_with(&self, token: &str, url: &str, payload: &Value) -> Result<Value, ToolError> {
        let resp = http_client(HTTP_TIMEOUT)
            .post(url)
            .bearer_auth(token)
            .json(payload)
            .send()
            .await
            .map_err(|e| ToolError::Http(format!("search console request failed: {e}")))?;
        let status = resp.status();
        let json: Value = resp.json().await.map_err(|e| {
            ToolError::Http(format!("search console: bad JSON response: {e}"))
        })?;
        if status == reqwest::StatusCode::UNAUTHORIZED {
            return Err(ToolError::Http(
                "401 Unauthorized from Search Console API".into(),
            ));
        }
        if !status.is_success() {
            let msg = json
                .get("error")
                .and_then(|e| e.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("unknown Search Console API error");
            return Err(ToolError::Http(format!(
                "search console API error (HTTP {}): {msg}",
                status.as_u16()
            )));
        }
        Ok(json)
    }

    /// List the Search Console properties the connected account can see.
    pub async fn list_sites(&self) -> Result<Vec<Site>, ToolError> {
        let body = self.api_get(&format!("{}/sites", self.api_base())).await?;
        Ok(parse_sites(&body))
    }

    /// Run one Search Analytics query over `[start, end]` grouped by
    /// `dimensions`, returning the parsed rows.
    pub async fn search_analytics(
        &self,
        site_url: &str,
        start: NaiveDate,
        end: NaiveDate,
        dimensions: &[String],
        row_limit: u64,
    ) -> Result<Vec<AnalyticsRow>, ToolError> {
        let url = format!(
            "{}/sites/{}/searchAnalytics/query",
            self.api_base(),
            urlencode(site_url),
        );
        let payload = serde_json::json!({
            "startDate": start.format("%Y-%m-%d").to_string(),
            "endDate": end.format("%Y-%m-%d").to_string(),
            "dimensions": dimensions,
            "rowLimit": row_limit,
        });
        let body = self.api_post(&url, &payload).await?;
        Ok(parse_analytics_rows(&body))
    }
}

impl Default for GSearchConsoleConnector {
    fn default() -> Self {
        Self::new()
    }
}

/// Never print the token in logs or Debug output — the struct holds no token
/// at all, and this impl makes that a compile-time guarantee.
impl std::fmt::Debug for GSearchConsoleConnector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GSearchConsoleConnector")
            .field("api_base", &self.api_base)
            .field("connected", &self.is_connected())
            .field("access_token", &"<redacted>")
            .finish()
    }
}

#[async_trait]
impl Connector for GSearchConsoleConnector {
    fn id(&self) -> &'static str {
        CONNECTOR_ID
    }

    fn name(&self) -> &'static str {
        "Google Search Console"
    }

    fn description(&self) -> &'static str {
        "Read-only Search Console: list properties and query search traffic (clicks, impressions, CTR, position) by query, page, country, device or date."
    }

    fn auth_kind(&self) -> &'static str {
        "oauth2"
    }

    fn is_connected(&self) -> bool {
        load_token(CONNECTOR_ID).map(|t| !t.access_token.trim().is_empty()).unwrap_or(false)
    }

    fn connect_url(&self) -> Result<String, String> {
        let cid = client_id().ok_or_else(|| {
            "Google OAuth client is not configured: set BOOM_GOOGLE_CLIENT_ID (and BOOM_GOOGLE_CLIENT_SECRET) \
             from a Google Cloud OAuth 2.0 client ID with the Search Console API enabled, then retry"
                .to_string()
        })?;
        Ok(build_connect_url(&cid))
    }

    fn oauth_authorize_url(&self, redirect_uri: &str, state: &str) -> Result<String, String> {
        let cid = client_id().ok_or_else(|| {
            "Google OAuth client is not configured: enter your Client ID and Client Secret \
             in the connector settings first (Google Cloud → OAuth 2.0 client)"
                .to_string()
        })?;
        // `state` is a server-minted single-use CSRF token (see
        // `crate::server::oauth_state`); the callback verifies it before
        // exchanging the code.
        Ok(format!(
            "{}&state={}",
            build_connect_url_with_redirect(&cid, redirect_uri),
            urlencode(state)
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
        let cid = client_id().ok_or_else(|| {
            "BOOM_GOOGLE_CLIENT_ID is not set — create an OAuth 2.0 client in Google Cloud first"
                .to_string()
        })?;
        // Desktop app clients have no secret (public client) — omit if empty.
        let secret = client_secret().unwrap_or_default();

        let body = if secret.is_empty() {
            format!(
                "code={}&client_id={}&redirect_uri={}&grant_type=authorization_code",
                urlencode(code),
                urlencode(&cid),
                urlencode(redirect_uri),
            )
        } else {
            format!(
                "code={}&client_id={}&client_secret={}&redirect_uri={}&grant_type=authorization_code",
                urlencode(code),
                urlencode(&cid),
                urlencode(&secret),
                urlencode(redirect_uri),
            )
        };
        let resp = http_client(HTTP_TIMEOUT)
            .post(OAUTH_TOKEN_URL)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(body)
            .send()
            .await
            .map_err(|e| format!("token exchange request failed: {e}"))?;
        let status = resp.status();
        let json: Value = resp
            .json()
            .await
            .map_err(|e| format!("token exchange: bad JSON: {e}"))?;
        if !status.is_success() {
            return Err(oauth_error(&json));
        }
        let access = json
            .get("access_token")
            .and_then(Value::as_str)
            .ok_or_else(|| "token exchange: missing access_token".to_string())?
            .to_string();
        let refresh = json
            .get("refresh_token")
            .and_then(Value::as_str)
            .map(str::to_string);
        let expires_at = json
            .get("expires_in")
            .and_then(Value::as_i64)
            .map(|s| now_secs() + s);

        let token = ConnectorToken {
            access_token: access,
            refresh_token: refresh,
            expires_at,
            extra: serde_json::json!({
                "client_id": cid,
                "obtained_at": now_secs(),
            }),
        };
        save_token(CONNECTOR_ID, &token)
            .map_err(|e| format!("failed saving search console token: {e}"))?;
        Ok(())
    }

    fn disconnect(&mut self) -> Result<(), String> {
        delete_token(CONNECTOR_ID)
            .map_err(|e| format!("failed deleting search console token: {e}"))?;
        Ok(())
    }

    fn register_tools(&self, reg: &mut ToolRegistry) {
        // `self.clone()` shares no secret (the token is reloaded from the
        // file on every call), so the tools stay usable even if the
        // original connector handle is dropped.
        reg.register(
            "gsearchconsole",
            GSearchConsoleSites {
                conn: self.clone(),
            },
        );
        reg.register(
            "gsearchconsole",
            GSearchConsoleSearchAnalytics {
                conn: self.clone(),
            },
        );
    }
}

// ---------------------------------------------------------------------------
// Tools
// ---------------------------------------------------------------------------

// ---------------- gsearchconsole_sites ----------------

pub struct GSearchConsoleSites {
    pub conn: GSearchConsoleConnector,
}

impl GSearchConsoleSites {
    pub fn new() -> Self {
        Self {
            conn: GSearchConsoleConnector::new(),
        }
    }
}

impl Default for GSearchConsoleSites {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Tool for GSearchConsoleSites {
    fn name(&self) -> &str {
        "gsearchconsole_sites"
    }

    fn description(&self) -> &str {
        "List the Google Search Console properties (sites) the connected Google account can see. Returns siteUrl and permissionLevel per property. Use first to find the siteUrl for gsearchconsole_search_analytics. Read-only."
    }

    fn schema(&self) -> Value {
        schema_of(&[], &[])
    }

    async fn execute(&self, _args: Value) -> Result<Value, ToolError> {
        let sites = self.conn.list_sites().await?;
        Ok(serde_json::json!({
            "sites": sites.iter().map(|s| serde_json::json!({
                "siteUrl": s.site_url,
                "permissionLevel": s.permission_level,
            })).collect::<Vec<_>>(),
        }))
    }
}

// ---------------- gsearchconsole_search_analytics ----------------

pub struct GSearchConsoleSearchAnalytics {
    pub conn: GSearchConsoleConnector,
}

impl GSearchConsoleSearchAnalytics {
    pub fn new() -> Self {
        Self {
            conn: GSearchConsoleConnector::new(),
        }
    }
}

impl Default for GSearchConsoleSearchAnalytics {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Tool for GSearchConsoleSearchAnalytics {
    fn name(&self) -> &str {
        "gsearchconsole_search_analytics"
    }

    fn description(&self) -> &str {
        "Query Google Search Console search traffic for one property: clicks, impressions, CTR and average position grouped by query (default), page, country, device, date or searchAppearance, for a YYYY-MM-DD date range. With compare=true it also pulls the previous equal-length period and flags rows whose clicks moved by 20% or more (moved=true). Read-only; data covers the last 16 months and lags 2-3 days. Rare queries are withheld by Google, so rows never sum exactly to the property total."
    }

    fn schema(&self) -> Value {
        schema_of(
            &[
                ("site_url", "string", "Search Console property, e.g. 'https://www.example.com/' or 'sc-domain:example.com' (from gsearchconsole_sites)"),
                ("start_date", "string", "Start date, YYYY-MM-DD"),
                ("end_date", "string", "End date, YYYY-MM-DD"),
                ("dimensions", "array", "Dimensions to group by (default [\"query\"]); up to 3 of: query, page, country, device, date, searchAppearance"),
                ("row_limit", "integer", "Max rows to return (default 25, max 100)"),
                ("compare", "boolean", "Also pull the previous equal-length period and flag rows whose clicks moved >= 20% (default false)"),
            ],
            &["site_url", "start_date", "end_date"],
        )
    }

    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let site_url = req_str(&args, "site_url")?;
        let start = parse_date(&req_str(&args, "start_date")?)?;
        let end = parse_date(&req_str(&args, "end_date")?)?;
        if start > end {
            return Err(ToolError::InvalidArgs(format!(
                "start_date {start} is after end_date {end}"
            )));
        }
        let dimensions = match args.get("dimensions") {
            None => vec!["query".to_string()],
            Some(Value::Array(a)) => a
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect(),
            Some(_) => {
                return Err(ToolError::InvalidArgs(
                    "dimensions must be an array of strings".to_string(),
                ));
            }
        };
        let dimensions = validate_dimensions(&dimensions)?;
        let row_limit = opt_u64(&args, "row_limit", DEFAULT_ROW_LIMIT).clamp(1, MAX_ROW_LIMIT);
        let compare = opt_bool(&args, "compare", false);

        let rows = self
            .conn
            .search_analytics(&site_url, start, end, &dimensions, row_limit)
            .await?;
        let total_clicks: f64 = rows.iter().map(|r| r.clicks).sum();
        let total_impressions: f64 = rows.iter().map(|r| r.impressions).sum();

        if !compare {
            return Ok(serde_json::json!({
                "site_url": site_url,
                "start_date": start.format("%Y-%m-%d").to_string(),
                "end_date": end.format("%Y-%m-%d").to_string(),
                "dimensions": dimensions,
                "rows": rows.iter().map(|r| serde_json::json!({
                    "keys": r.keys,
                    "clicks": r.clicks,
                    "impressions": r.impressions,
                    "ctr": r.ctr,
                    "position": r.position,
                })).collect::<Vec<_>>(),
                "totals": { "clicks": total_clicks, "impressions": total_impressions },
            }));
        }

        let (prev_start, prev_end) = previous_period(start, end);
        let prev_rows = self
            .conn
            .search_analytics(&site_url, prev_start, prev_end, &dimensions, row_limit)
            .await?;
        let prev_total_clicks: f64 = prev_rows.iter().map(|r| r.clicks).sum();
        let prev_total_impressions: f64 = prev_rows.iter().map(|r| r.impressions).sum();
        Ok(serde_json::json!({
            "site_url": site_url,
            "start_date": start.format("%Y-%m-%d").to_string(),
            "end_date": end.format("%Y-%m-%d").to_string(),
            "dimensions": dimensions,
            "rows": join_compare(rows, prev_rows),
            "totals": { "clicks": total_clicks, "impressions": total_impressions },
            "compared_with": {
                "start_date": prev_start.format("%Y-%m-%d").to_string(),
                "end_date": prev_end.format("%Y-%m-%d").to_string(),
                "totals": { "clicks": prev_total_clicks, "impressions": prev_total_impressions },
            },
        }))
    }
}

// ---------------------------------------------------------------------------
// Tests (all offline — no Google network access)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connectors::Connector as _;

    // Serialize tests that mutate process-global env vars.

    struct EnvGuard {
        saved: Vec<(String, Option<String>)>,
    }

    impl EnvGuard {
        fn set(pairs: &[(&str, &str)]) -> Self {
            let saved = pairs
                .iter()
                .map(|(k, _)| (k.to_string(), std::env::var(k).ok()))
                .collect();
            for (k, v) in pairs {
                std::env::set_var(k, v);
            }
            EnvGuard { saved }
        }
        fn unset(keys: &[&str]) -> Self {
            let saved = keys
                .iter()
                .map(|k| (k.to_string(), std::env::var(k).ok()))
                .collect();
            for k in keys {
                std::env::remove_var(k);
            }
            EnvGuard { saved }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            for (k, v) in &self.saved {
                match v {
                    Some(val) => std::env::set_var(k, val),
                    None => std::env::remove_var(k),
                }
            }
        }
    }

    /// Point BOOM_HOME at an empty temp dir so token lookups see "not
    /// connected" deterministically.
    fn isolated_home() -> (tempfile::TempDir, EnvGuard) {
        let dir = tempfile::tempdir().expect("tempdir");
        let guard = EnvGuard::set(&[("BOOM_HOME", dir.path().to_str().unwrap())]);
        (dir, guard)
    }

    /// Raw-TCP mock: serves queued (status, body) responses in order and
    /// captures each request's method, path and body for assertion.
    async fn mock_server(
        responses: Vec<(u16, &'static str)>,
    ) -> (String, tokio::task::JoinHandle<Vec<(String, String, String)>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock server");
        let addr = listener.local_addr().expect("local addr");
        let count = responses.len();
        let handle = tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let mut captured = Vec::new();
            let mut responses = responses.into_iter();
            for _ in 0..count {
                let (mut sock, _) = listener.accept().await.expect("accept");
                // Read headers first.
                let mut head: Vec<u8> = Vec::new();
                let mut buf = vec![0u8; 8192];
                loop {
                    let n = sock.read(&mut buf).await.expect("read");
                    if n == 0 {
                        break;
                    }
                    head.extend_from_slice(&buf[..n]);
                    if head.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                let head_end = head
                    .windows(4)
                    .position(|w| w == b"\r\n\r\n")
                    .map(|i| i + 4)
                    .unwrap_or(head.len());
                let head_text = String::from_utf8_lossy(&head[..head_end]).into_owned();
                let content_len: usize = head_text
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        if k.trim().eq_ignore_ascii_case("content-length") {
                            v.trim().parse().ok()
                        } else {
                            None
                        }
                    })
                    .unwrap_or(0);
                let mut body_bytes = head[head_end..].to_vec();
                while body_bytes.len() < content_len {
                    let n = sock.read(&mut buf).await.expect("read body");
                    if n == 0 {
                        break;
                    }
                    body_bytes.extend_from_slice(&buf[..n]);
                }
                let mut lines = head_text.lines();
                let request_line = lines.next().unwrap_or("").to_string();
                let mut parts = request_line.split_whitespace();
                let method = parts.next().unwrap_or("").to_string();
                let path = parts.next().unwrap_or("").to_string();
                captured.push((method, path, String::from_utf8_lossy(&body_bytes).into_owned()));
                let (status, body) = responses.next().unwrap_or((200, "{}"));
                let reason = match status {
                    200 => "OK",
                    400 => "Bad Request",
                    401 => "Unauthorized",
                    403 => "Forbidden",
                    404 => "Not Found",
                    _ => "Error",
                };
                let resp = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                sock.write_all(resp.as_bytes()).await.expect("write");
            }
            captured
        });
        (format!("http://{addr}"), handle)
    }

    async fn save_test_token() {
        save_token(
            CONNECTOR_ID,
            &ConnectorToken {
                access_token: "ya29.test".to_string(),
                refresh_token: Some("refresh.test".to_string()),
                expires_at: Some(now_secs() + 3600),
                extra: serde_json::json!({}),
            },
        )
        .unwrap();
    }

    const SITES_FIXTURE: &str = r#"{"siteEntry":[
      {"siteUrl":"sc-domain:example.com","permissionLevel":"siteFullUser"},
      {"siteUrl":"https://www.example.com/","permissionLevel":"siteOwner"}
    ]}"#;

    const ANALYTICS_FIXTURE: &str = r#"{"rows":[
      {"keys":["buy shoes"],"clicks":120,"impressions":3000,"ctr":0.04,"position":3.2},
      {"keys":["cheap shoes"],"clicks":40,"impressions":900,"ctr":0.044,"position":7.8}
    ],"responseAggregationType":"byPage"}"#;

    const ANALYTICS_PREV_FIXTURE: &str = r#"{"rows":[
      {"keys":["buy shoes"],"clicks":100,"impressions":2800,"ctr":0.036,"position":3.5},
      {"keys":["cheap shoes"],"clicks":60,"impressions":1000,"ctr":0.06,"position":6.1}
    ]}"#;

    #[test]
    fn connector_identity() {
        let c = GSearchConsoleConnector::new();
        assert_eq!(c.id(), "gsearchconsole");
        assert_eq!(c.name(), "Google Search Console");
        assert_eq!(c.auth_kind(), "oauth2");
        assert!(!c.description().is_empty());
        assert!(c.description().contains("Read-only"));
    }

    #[tokio::test]
    async fn connect_url_contains_scope_and_client_id() {
        let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
        let _guard = EnvGuard::set(&[("BOOM_GOOGLE_CLIENT_ID", "test-client-id-123")]);
        let url = GSearchConsoleConnector::new()
            .connect_url()
            .expect("connect_url with env client id");
        assert!(url.starts_with("https://accounts.google.com/o/oauth2/v2/auth?"));
        assert!(url.contains("client_id=test-client-id-123"), "url={url}");
        assert!(url.contains("response_type=code"));
        assert!(url.contains("access_type=offline"));
        assert!(url.contains("prompt=consent"));
        // Read-only scope only — never the write scope.
        assert!(url.contains("webmasters.readonly"), "url={url}");
        assert!(!url.contains("webmasters%20"), "only one scope: {url}");
        assert!(
            url.contains(&urlencode(
                "http://localhost:18080/api/connectors/gsearchconsole/callback"
            )),
            "url={url}"
        );
    }

    #[tokio::test]
    async fn connect_url_errors_without_client_id() {
        let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
        let (_dir, _home) = isolated_home(); // no token file to fall back to
        let _guard = EnvGuard::unset(&["BOOM_GOOGLE_CLIENT_ID"]);
        let err = GSearchConsoleConnector::new().connect_url().unwrap_err();
        assert!(err.contains("BOOM_GOOGLE_CLIENT_ID"), "err={err}");
    }

    #[tokio::test]
    async fn oauth_authorize_url_uses_dynamic_redirect() {
        let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
        let (_dir, _home) = isolated_home();
        let _guard = EnvGuard::set(&[("BOOM_GOOGLE_CLIENT_ID", "test-client-id-123")]);
        let redirect = "http://127.0.0.1:9999/api/connectors/gsearchconsole/oauth/callback";
        let state = "0123456789abcdef0123456789abcdef";
        let url = GSearchConsoleConnector::new()
            .oauth_authorize_url(redirect, state)
            .expect("oauth_authorize_url");
        assert!(
            url.contains(&urlencode(redirect)),
            "redirect_uri must be the dynamic one, url={url}"
        );
        assert!(!url.contains("localhost%3A18080"), "must not use the static URI");
        assert!(
            url.contains(&format!("state={state}")),
            "state param must be present, url={url}"
        );
    }

    #[test]
    fn schemas_are_valid() {
        let mut reg = ToolRegistry::default();
        GSearchConsoleConnector::new().register_tools(&mut reg);
        for name in ["gsearchconsole_sites", "gsearchconsole_search_analytics"] {
            let tool = reg.get(name).unwrap_or_else(|| panic!("tool '{name}' missing"));
            assert!(!tool.description().is_empty());
            let schema = tool.schema();
            let obj = schema.as_object().expect("schema is object");
            assert_eq!(obj.get("type").and_then(|t| t.as_str()), Some("object"));
            let props = obj
                .get("properties")
                .and_then(|p| p.as_object())
                .expect("schema has properties");
            for req in obj
                .get("required")
                .and_then(|r| r.as_array())
                .cloned()
                .unwrap_or_default()
            {
                let key = req.as_str().expect("required entry is string");
                assert!(props.contains_key(key), "required '{key}' missing in {name}");
            }
        }
        assert_eq!(reg.tools_in_toolset("gsearchconsole").len(), 2);
    }

    #[test]
    fn parse_sites_reads_entries() {
        let body: Value = serde_json::from_str(SITES_FIXTURE).unwrap();
        let sites = parse_sites(&body);
        assert_eq!(sites.len(), 2);
        assert_eq!(sites[0].site_url, "sc-domain:example.com");
        assert_eq!(sites[0].permission_level, "siteFullUser");
        assert_eq!(sites[1].site_url, "https://www.example.com/");
        assert_eq!(parse_sites(&serde_json::json!({})).len(), 0);
    }

    #[test]
    fn parse_analytics_rows_reads_metrics() {
        let body: Value = serde_json::from_str(ANALYTICS_FIXTURE).unwrap();
        let rows = parse_analytics_rows(&body);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].keys, vec!["buy shoes"]);
        assert_eq!(rows[0].clicks, 120.0);
        assert_eq!(rows[0].impressions, 3000.0);
        assert!((rows[0].ctr - 0.04).abs() < 1e-9);
        assert!((rows[0].position - 3.2).abs() < 1e-9);
        assert_eq!(parse_analytics_rows(&serde_json::json!({})).len(), 0);
    }

    #[test]
    fn pct_change_handles_zero_previous() {
        assert_eq!(pct_change(120.0, 100.0), Some(20.0));
        let down = pct_change(40.0, 60.0).expect("change");
        assert!((down - (-100.0 / 3.0)).abs() < 1e-9, "got {down}");
        assert_eq!(pct_change(10.0, 0.0), None);
        assert_eq!(pct_change(0.0, 0.0), None);
    }

    #[test]
    fn previous_period_is_same_length_ending_day_before() {
        let start = NaiveDate::from_ymd_opt(2026, 11, 13).unwrap();
        let end = NaiveDate::from_ymd_opt(2026, 11, 19).unwrap();
        let (ps, pe) = previous_period(start, end);
        assert_eq!(ps.to_string(), "2026-11-06");
        assert_eq!(pe.to_string(), "2026-11-12");
        // Single-day period: previous day.
        let (ps, pe) = previous_period(start, start);
        assert_eq!(ps.to_string(), "2026-11-12");
        assert_eq!(pe.to_string(), "2026-11-12");
    }

    #[test]
    fn parse_date_rejects_bad_input() {
        assert!(parse_date("2026-11-01").is_ok());
        assert!(parse_date("2026-13-01").is_err());
        assert!(parse_date("11/01/2026").is_err());
        assert!(parse_date("").is_err());
    }

    #[test]
    fn validate_dimensions_accepts_allowlist_only() {
        assert!(validate_dimensions(&["query".to_string()]).is_ok());
        assert!(validate_dimensions(&["query".to_string(), "page".to_string()]).is_ok());
        assert!(validate_dimensions(&["brandedClassification".to_string()]).is_err());
        assert!(validate_dimensions(&["foo".to_string()]).is_err());
        assert!(validate_dimensions(&[]).is_err());
        assert!(validate_dimensions(&[
            "query".to_string(),
            "page".to_string(),
            "country".to_string(),
            "device".to_string(),
        ])
        .is_err());
    }

    #[test]
    fn join_compare_flags_20_percent_moves() {
        let current: Vec<AnalyticsRow> =
            parse_analytics_rows(&serde_json::from_str(ANALYTICS_FIXTURE).unwrap());
        let prev: Vec<AnalyticsRow> =
            parse_analytics_rows(&serde_json::from_str(ANALYTICS_PREV_FIXTURE).unwrap());
        let joined = join_compare(current, prev);
        assert_eq!(joined.len(), 2);
        // "buy shoes": 100 -> 120 clicks = +20% exactly -> moved.
        assert_eq!(joined[0]["clicks_prev"], serde_json::json!(100.0));
        assert_eq!(joined[0]["clicks_change_pct"], serde_json::json!(20.0));
        assert_eq!(joined[0]["moved"], serde_json::json!(true));
        // "cheap shoes": 60 -> 40 clicks = -33.3% -> moved.
        let cheap_change = joined[1]["clicks_change_pct"]
            .as_f64()
            .expect("change pct is a number");
        assert!(
            (cheap_change - (-100.0 / 3.0)).abs() < 1e-9,
            "got {cheap_change}"
        );
        assert_eq!(joined[1]["moved"], serde_json::json!(true));
        // A row with no previous period has null prev + not moved.
        let joined = join_compare(
            parse_analytics_rows(&serde_json::from_str(ANALYTICS_FIXTURE).unwrap()),
            vec![],
        );
        assert_eq!(joined[0]["clicks_prev"], Value::Null);
        assert_eq!(joined[0]["clicks_change_pct"], Value::Null);
        assert_eq!(joined[0]["moved"], serde_json::json!(false));
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn tools_degrade_honestly_when_not_connected() {
        let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
        let (_dir, _home) = isolated_home();

        let err = GSearchConsoleSites::new()
            .execute(serde_json::json!({}))
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::Other(_)), "err={err}");
        assert!(err.to_string().contains("not connected"), "err={err}");

        let err = GSearchConsoleSearchAnalytics::new()
            .execute(serde_json::json!({
                "site_url": "sc-domain:example.com",
                "start_date": "2026-11-13",
                "end_date": "2026-11-19",
            }))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("not connected"), "err={err}");
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn sites_tool_lists_properties_from_mock() {
        let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
        let (_dir, _home) = isolated_home();
        save_test_token().await;
        let (base, handle) = mock_server(vec![(200, SITES_FIXTURE)]).await;
        let conn = GSearchConsoleConnector::with_api_base(base);
        let sites = conn.list_sites().await.expect("list_sites");
        assert_eq!(sites.len(), 2);
        assert_eq!(sites[1].site_url, "https://www.example.com/");
        let reqs = handle.await.expect("mock done");
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].0, "GET");
        assert_eq!(reqs[0].1, "/sites");
        assert!(
            !reqs[0].2.contains("ya29.test"),
            "token must not be in the request body"
        );
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn analytics_tool_posts_query_and_compares() {
        let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
        let (_dir, _home) = isolated_home();
        save_test_token().await;
        let (base, handle) = mock_server(vec![
            (200, ANALYTICS_FIXTURE),
            (200, ANALYTICS_PREV_FIXTURE),
        ])
        .await;
        // Drive the whole tool (arg parsing, both period calls, the join)
        // against the mock through an injected API base.
        let tool = GSearchConsoleSearchAnalytics {
            conn: GSearchConsoleConnector::with_api_base(base),
        };
        let out = tool
            .execute(serde_json::json!({
                "site_url": "sc-domain:example.com",
                "start_date": "2026-11-13",
                "end_date": "2026-11-19",
                "compare": true,
            }))
            .await
            .expect("analytics tool with compare");
        let rows = out["rows"].as_array().expect("rows array");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["keys"], serde_json::json!(["buy shoes"]));
        assert_eq!(rows[0]["clicks"], serde_json::json!(120.0));
        assert_eq!(rows[0]["clicks_prev"], serde_json::json!(100.0));
        assert_eq!(rows[0]["clicks_change_pct"], serde_json::json!(20.0));
        assert_eq!(rows[0]["moved"], serde_json::json!(true));
        assert_eq!(out["totals"]["clicks"], serde_json::json!(160.0));
        assert_eq!(out["compared_with"]["start_date"], serde_json::json!("2026-11-06"));
        assert_eq!(out["compared_with"]["end_date"], serde_json::json!("2026-11-12"));
        assert_eq!(
            out["compared_with"]["totals"]["clicks"],
            serde_json::json!(160.0)
        );
        let reqs = handle.await.expect("mock done");
        assert_eq!(reqs.len(), 2);
        for (method, path, body) in &reqs {
            assert_eq!(method, "POST");
            assert!(path.contains("/searchAnalytics/query"), "path={path}");
            let parsed: Value = serde_json::from_str(body).expect("request body is JSON");
            assert_eq!(parsed["dimensions"], serde_json::json!(["query"]));
            assert_eq!(parsed["rowLimit"], serde_json::json!(25));
        }
        // Current period first, previous period second.
        let first: Value = serde_json::from_str(&reqs[0].2).unwrap();
        assert_eq!(first["startDate"], serde_json::json!("2026-11-13"));
        assert_eq!(first["endDate"], serde_json::json!("2026-11-19"));
        let second: Value = serde_json::from_str(&reqs[1].2).unwrap();
        assert_eq!(second["startDate"], serde_json::json!("2026-11-06"));
        assert_eq!(second["endDate"], serde_json::json!("2026-11-12"));
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn analytics_tool_rejects_bad_dates_and_dimensions() {
        let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
        let (_dir, _home) = isolated_home();
        save_test_token().await;
        // Bad date format — no HTTP call is made.
        let err = GSearchConsoleSearchAnalytics::new()
            .execute(serde_json::json!({
                "site_url": "sc-domain:example.com",
                "start_date": "13-11-2026",
                "end_date": "2026-11-19",
            }))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("YYYY-MM-DD"), "err={err}");
        // Start after end.
        let err = GSearchConsoleSearchAnalytics::new()
            .execute(serde_json::json!({
                "site_url": "sc-domain:example.com",
                "start_date": "2026-11-19",
                "end_date": "2026-11-13",
            }))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("after end_date"), "err={err}");
        // Unknown dimension.
        let err = GSearchConsoleSearchAnalytics::new()
            .execute(serde_json::json!({
                "site_url": "sc-domain:example.com",
                "start_date": "2026-11-13",
                "end_date": "2026-11-19",
                "dimensions": ["brandedClassification"],
            }))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("unsupported dimension"), "err={err}");
    }
}
