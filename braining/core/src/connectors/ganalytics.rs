//! Google Analytics connector — read-only GA4 properties + Data API reports.
//!
//! Wraps the Google Analytics Data API v1 (`analyticsdata/v1beta`) for
//! reports and the Admin API v1 (`analyticsadmin/v1beta`) for listing
//! properties. Auth is standard Google OAuth2 (authorization-code flow
//! with offline access), the same mechanism as the Gmail connector: the
//! user opens the URL from [`Connector::connect_url`], authorizes the app
//! in the browser, then pastes the authorization `code` back into Dias
//! (`exchange_code`).
//!
//! The token lives in `$DIAS_HOME/connectors/ganalytics.json` (mode
//! 0600), written atomically by the `super::` token helpers. Tokens are
//! never logged. The OAuth client is the user's own Google Cloud client
//! (`DIAS_GOOGLE_CLIENT_ID` / `DIAS_GOOGLE_CLIENT_SECRET` env vars, or the
//! UI-saved config) — exactly like Gmail/Calendar/Drive/Search Console.
//!
//! Scopes (read-only — the connector can never change a property):
//!   * `https://www.googleapis.com/auth/analytics.readonly`
//!
//! Tools:
//!   * `ganalytics_properties` — list the GA4 properties the account can
//!     see (account + property id + display name).
//!   * `ganalytics_report` — sessions / users / views / key events grouped
//!     by date (default), channel, country, device or page path, for a
//!     date range; with `compare: true` it also pulls the previous
//!     equal-length period and flags rows whose sessions or total users
//!     moved by >= 20% (the "Monday Website Check" shape).
//!
//! GA4 data is typically delayed 24–48 hours behind the live site, and
//! rows are subject to Google's thresholds/sampling, so grouped rows
//! never sum exactly to the property total. `keyEvents` is the current
//! API name for what GA4 used to call conversions (renamed March 2024);
//! it is 0 for a property with no events marked as key events. The `date`
//! dimension comes back as `YYYYMMDD` in report rows.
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

/// Token file id under `$DIAS_HOME/connectors/`.
const CONNECTOR_ID: &str = "ganalytics";

const OAUTH_AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const OAUTH_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const DATA_API_BASE: &str = "https://analyticsdata.googleapis.com/v1beta";
const ADMIN_API_BASE: &str = "https://analyticsadmin.googleapis.com/v1beta";

/// Documented redirect URI. The code is pasted manually into `exchange_code`
/// until a local callback server exists.
const REDIRECT_URI: &str = "http://localhost:18080/api/connectors/ganalytics/callback";

const SCOPES: &str = "https://www.googleapis.com/auth/analytics.readonly";

/// Every HTTP call (OAuth + Analytics APIs) gets this deadline.
const HTTP_TIMEOUT: Duration = Duration::from_secs(30);

/// Refresh a bit early so a call started just before expiry still succeeds.
const EXPIRY_SKEW_SECS: i64 = 60;

/// Honest-degrade message returned by every tool while not connected.
pub const NOT_CONNECTED_MSG: &str =
    "google analytics is not connected — open Settings → Connectors to connect";

/// Dimensions the report query accepts. `sessionDefaultChannelGroup` is
/// the current API name (the older `sessionDefaultChannel` does not exist
/// in the Data API schema).
const ALLOWED_DIMENSIONS: [&str; 5] = [
    "date",
    "sessionDefaultChannelGroup",
    "country",
    "deviceCategory",
    "pagePath",
];

/// Metrics the report query accepts. `keyEvents` is the current API name
/// for what GA4 used to call conversions (renamed March 2024).
const ALLOWED_METRICS: [&str; 4] = ["sessions", "totalUsers", "screenPageViews", "keyEvents"];

/// Default metrics when the caller does not specify any.
const DEFAULT_METRICS: [&str; 4] = ["sessions", "totalUsers", "screenPageViews", "keyEvents"];

/// Default / maximum rows a single tool call returns (the API allows up to
/// 250,000; the cap keeps one call from flooding the turn context).
const DEFAULT_ROW_LIMIT: u64 = 25;
const MAX_ROW_LIMIT: u64 = 100;

/// A row whose sessions or total users moved by at least this much versus
/// the previous period is flagged `moved: true` in compare mode.
const MOVE_THRESHOLD_PCT: f64 = 20.0;

/// Metrics whose movement decides the `moved` flag. When the caller asks
/// for neither, any requested metric moving >= 20% flags the row.
const MOVE_METRICS: [&str; 2] = ["sessions", "totalUsers"];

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
    if let Ok(v) = std::env::var("DIAS_GOOGLE_CLIENT_ID") {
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
    if let Ok(v) = std::env::var("DIAS_GOOGLE_CLIENT_SECRET") {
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

/// One GA4 property from `GET /v1beta/accountSummaries`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Property {
    pub account_id: String,
    pub account_name: String,
    pub property_id: String,
    pub display_name: String,
}

/// Parse the `GET /accountSummaries` response, flattening each account's
/// property summaries into one row per property. Unknown/missing fields
/// degrade to empty strings rather than failing the whole list.
pub fn parse_properties(body: &Value) -> Vec<Property> {
    let mut out = Vec::new();
    let Some(accounts) = body.get("accountSummaries").and_then(Value::as_array) else {
        return out;
    };
    for account in accounts {
        let account_resource = account
            .get("account")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let account_id = account_resource
            .strip_prefix("accounts/")
            .unwrap_or(&account_resource)
            .to_string();
        let account_name = account
            .get("displayName")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let Some(props) = account
            .get("propertySummaries")
            .and_then(Value::as_array)
        else {
            continue;
        };
        for p in props {
            let property_resource = p
                .get("property")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let property_id = property_resource
                .strip_prefix("properties/")
                .unwrap_or(&property_resource)
                .to_string();
            if property_id.is_empty() {
                continue;
            }
            out.push(Property {
                account_id: account_id.clone(),
                account_name: account_name.clone(),
                property_id,
                display_name: p
                    .get("displayName")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            });
        }
    }
    out
}

/// One row of a Data API `runReport` response. `values` are aligned with
/// the metrics requested, in request order.
#[derive(Debug, Clone, PartialEq)]
pub struct ReportRow {
    pub keys: Vec<String>,
    pub values: Vec<f64>,
}

/// Parse the `rows` of a `runReport` response. Metric values arrive as
/// strings ("123", "45.6"); unparsable values degrade to 0.0 rather than
/// failing the whole report.
pub fn parse_report_rows(body: &Value) -> Vec<ReportRow> {
    body.get("rows")
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .map(|r| ReportRow {
                    keys: r
                        .get("dimensionValues")
                        .and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .filter_map(|v| v.get("value").and_then(Value::as_str))
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default(),
                    values: r
                        .get("metricValues")
                        .and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .map(|v| {
                                    v.get("value")
                                        .and_then(Value::as_str)
                                        .and_then(|s| s.parse::<f64>().ok())
                                        .unwrap_or(0.0)
                                })
                                .collect()
                        })
                        .unwrap_or_default(),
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

/// Accept a bare numeric property id ("123456789") or a resource name
/// ("properties/123456789"); anything else is rejected with a clear error.
pub fn normalize_property_id(raw: &str) -> Result<String, ToolError> {
    let id = raw
        .trim()
        .strip_prefix("properties/")
        .unwrap_or(raw.trim())
        .to_string();
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_digit()) {
        return Err(ToolError::InvalidArgs(format!(
            "invalid property id '{raw}' — use the numeric id from ganalytics_properties (e.g. '123456789')"
        )));
    }
    Ok(id)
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

/// Validate the requested metrics against the API's allowlist.
pub fn validate_metrics(metrics: &[String]) -> Result<Vec<String>, ToolError> {
    if metrics.is_empty() {
        return Err(ToolError::InvalidArgs(
            "metrics must not be empty".to_string(),
        ));
    }
    if metrics.len() > ALLOWED_METRICS.len() {
        return Err(ToolError::InvalidArgs(format!(
            "at most {} metrics per query",
            ALLOWED_METRICS.len()
        )));
    }
    for m in metrics {
        if !ALLOWED_METRICS.contains(&m.as_str()) {
            return Err(ToolError::InvalidArgs(format!(
                "unsupported metric '{m}' — use one of: {}",
                ALLOWED_METRICS.join(", ")
            )));
        }
    }
    Ok(metrics.to_vec())
}

/// Join current-period rows with the previous period's rows on their
/// dimension keys, attaching `<metric>_prev` and `<metric>_change_pct`
/// (null when the previous value is zero) per requested metric, plus the
/// `moved` flag (|Δsessions| or |ΔtotalUsers| >= 20% when either is
/// requested, otherwise any requested metric >= 20%). Rows only in the
/// previous period are dropped — the report is about the current period.
pub fn join_compare(
    current: Vec<ReportRow>,
    prev: Vec<ReportRow>,
    metrics: &[String],
) -> Vec<Value> {
    use std::collections::HashMap;
    let prev_by_key: HashMap<Vec<String>, &ReportRow> =
        prev.iter().map(|r| (r.keys.clone(), r)).collect();
    // Which metric positions decide `moved`: sessions/totalUsers when
    // present, otherwise every requested metric.
    let move_idx: Vec<usize> = {
        let preferred: Vec<usize> = metrics
            .iter()
            .enumerate()
            .filter(|(_, m)| MOVE_METRICS.contains(&m.as_str()))
            .map(|(i, _)| i)
            .collect();
        if preferred.is_empty() {
            (0..metrics.len()).collect()
        } else {
            preferred
        }
    };
    current
        .into_iter()
        .map(|row| {
            let prev_row = prev_by_key.get(&row.keys);
            let mut obj = serde_json::json!({ "keys": row.keys });
            let mut moved = false;
            for (i, metric) in metrics.iter().enumerate() {
                let current_val = row.values.get(i).copied().unwrap_or(0.0);
                let prev_val = prev_row.and_then(|p| p.values.get(i).copied());
                let change = prev_val.and_then(|p| pct_change(current_val, p));
                if move_idx.contains(&i)
                    && change.map(|c| c.abs() >= MOVE_THRESHOLD_PCT).unwrap_or(false)
                {
                    moved = true;
                }
                obj[metric.as_str()] = serde_json::json!(current_val);
                obj[format!("{metric}_prev")] = prev_val
                    .map(serde_json::Value::from)
                    .unwrap_or(Value::Null);
                obj[format!("{metric}_change_pct")] = change
                    .map(serde_json::Value::from)
                    .unwrap_or(Value::Null);
            }
            obj["moved"] = serde_json::json!(moved);
            obj
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Connector
// ---------------------------------------------------------------------------

/// Google Analytics connector. Holds no secret: the token is reloaded
/// from the token file on every call, so `exchange_code`/`disconnect` take
/// effect immediately. The API bases are injectable so tests can drive a
/// local mock server.
#[derive(Clone)]
pub struct GAnalyticsConnector {
    data_base: String,
    admin_base: String,
}

impl GAnalyticsConnector {
    /// Production constructor: real Analytics APIs, token from `$DIAS_HOME`.
    pub fn new() -> Self {
        Self::with_api_bases(DATA_API_BASE, ADMIN_API_BASE)
    }

    /// Constructor with an explicit API base for both APIs — tests drive a
    /// local mock server through this (the Data and Admin paths differ, so
    /// one mock serves both).
    pub fn with_api_base(api_base: impl Into<String>) -> Self {
        let base: String = api_base.into();
        Self::with_api_bases(&base, &base)
    }

    /// Constructor with explicit bases for the Data API and the Admin API.
    pub fn with_api_bases(data_base: impl Into<String>, admin_base: impl Into<String>) -> Self {
        let trim = |s: String| s.trim_end_matches('/').to_string();
        Self {
            data_base: trim(data_base.into()),
            admin_base: trim(admin_base.into()),
        }
    }

    fn data_base(&self) -> &str {
        &self.data_base
    }

    fn admin_base(&self) -> &str {
        &self.admin_base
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
                "analytics access token expired and no refresh token is stored — reconnect via Settings → Connectors".to_string(),
            )
        })?;
        let cid = client_id().ok_or_else(|| {
            ToolError::Other(
                "Google OAuth client id is missing (set DIAS_GOOGLE_CLIENT_ID)".to_string(),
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
            ToolError::Other(format!("failed saving refreshed analytics token: {e}"))
        })?;
        Ok(access)
    }

    /// GET an Analytics API URL, retrying once with a forced refresh on 401.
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
            .map_err(|e| ToolError::Http(format!("analytics request failed: {e}")))?;
        let status = resp.status();
        let json: Value = resp
            .json()
            .await
            .map_err(|e| ToolError::Http(format!("analytics: bad JSON response: {e}")))?;
        if status == reqwest::StatusCode::UNAUTHORIZED {
            return Err(ToolError::Http(
                "401 Unauthorized from Google Analytics API".into(),
            ));
        }
        if !status.is_success() {
            let msg = json
                .get("error")
                .and_then(|e| e.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("unknown Google Analytics API error");
            return Err(ToolError::Http(format!(
                "analytics API error (HTTP {}): {msg}",
                status.as_u16()
            )));
        }
        Ok(json)
    }

    /// POST an Analytics API URL, retrying once with a forced refresh on 401.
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
            .map_err(|e| ToolError::Http(format!("analytics request failed: {e}")))?;
        let status = resp.status();
        let json: Value = resp.json().await.map_err(|e| {
            ToolError::Http(format!("analytics: bad JSON response: {e}"))
        })?;
        if status == reqwest::StatusCode::UNAUTHORIZED {
            return Err(ToolError::Http(
                "401 Unauthorized from Google Analytics API".into(),
            ));
        }
        if !status.is_success() {
            let msg = json
                .get("error")
                .and_then(|e| e.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("unknown Google Analytics API error");
            return Err(ToolError::Http(format!(
                "analytics API error (HTTP {}): {msg}",
                status.as_u16()
            )));
        }
        Ok(json)
    }

    /// List the GA4 properties the connected account can see.
    pub async fn list_properties(&self) -> Result<Vec<Property>, ToolError> {
        let body = self
            .api_get(&format!("{}/accountSummaries?pageSize=200", self.admin_base()))
            .await?;
        Ok(parse_properties(&body))
    }

    /// Run one Data API report over `[start, end]` grouped by `dimensions`
    /// with `metrics`, returning the parsed rows (values aligned with
    /// `metrics`, in request order).
    pub async fn run_report(
        &self,
        property_id: &str,
        start: NaiveDate,
        end: NaiveDate,
        dimensions: &[String],
        metrics: &[String],
        row_limit: u64,
    ) -> Result<Vec<ReportRow>, ToolError> {
        let url = format!(
            "{}/properties/{property_id}:runReport",
            self.data_base(),
        );
        let payload = serde_json::json!({
            "dateRanges": [{
                "startDate": start.format("%Y-%m-%d").to_string(),
                "endDate": end.format("%Y-%m-%d").to_string(),
            }],
            "dimensions": dimensions.iter().map(|d| serde_json::json!({ "name": d })).collect::<Vec<_>>(),
            "metrics": metrics.iter().map(|m| serde_json::json!({ "name": m })).collect::<Vec<_>>(),
            "limit": row_limit.to_string(),
        });
        let body = self.api_post(&url, &payload).await?;
        Ok(parse_report_rows(&body))
    }
}

impl Default for GAnalyticsConnector {
    fn default() -> Self {
        Self::new()
    }
}

/// Never print the token in logs or Debug output — the struct holds no token
/// at all, and this impl makes that a compile-time guarantee.
impl std::fmt::Debug for GAnalyticsConnector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GAnalyticsConnector")
            .field("data_base", &self.data_base)
            .field("admin_base", &self.admin_base)
            .field("connected", &self.is_connected())
            .field("access_token", &"<redacted>")
            .finish()
    }
}

#[async_trait]
impl Connector for GAnalyticsConnector {
    fn id(&self) -> &'static str {
        CONNECTOR_ID
    }

    fn name(&self) -> &'static str {
        "Google Analytics"
    }

    fn description(&self) -> &'static str {
        "Read-only Google Analytics: list GA4 properties and run reports (sessions, users, views, key events) by date, channel, country, device or page path."
    }

    fn auth_kind(&self) -> &'static str {
        "oauth2"
    }

    fn is_connected(&self) -> bool {
        load_token(CONNECTOR_ID).map(|t| !t.access_token.trim().is_empty()).unwrap_or(false)
    }

    fn connect_url(&self) -> Result<String, String> {
        let cid = client_id().ok_or_else(|| {
            "Google OAuth client is not configured: set DIAS_GOOGLE_CLIENT_ID (and DIAS_GOOGLE_CLIENT_SECRET) \
             from a Google Cloud OAuth 2.0 client ID with the Google Analytics APIs enabled, then retry"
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
            "DIAS_GOOGLE_CLIENT_ID is not set — create an OAuth 2.0 client in Google Cloud first"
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
            .map_err(|e| format!("failed saving analytics token: {e}"))?;
        Ok(())
    }

    fn disconnect(&mut self) -> Result<(), String> {
        delete_token(CONNECTOR_ID)
            .map_err(|e| format!("failed deleting analytics token: {e}"))?;
        Ok(())
    }

    fn register_tools(&self, reg: &mut ToolRegistry) {
        // `self.clone()` shares no secret (the token is reloaded from the
        // file on every call), so the tools stay usable even if the
        // original connector handle is dropped.
        reg.register(
            "ganalytics",
            GAnalyticsProperties {
                conn: self.clone(),
            },
        );
        reg.register(
            "ganalytics",
            GAnalyticsReport {
                conn: self.clone(),
            },
        );
    }
}

// ---------------------------------------------------------------------------
// Tools
// ---------------------------------------------------------------------------

// ---------------- ganalytics_properties ----------------

pub struct GAnalyticsProperties {
    pub conn: GAnalyticsConnector,
}

impl GAnalyticsProperties {
    pub fn new() -> Self {
        Self {
            conn: GAnalyticsConnector::new(),
        }
    }
}

impl Default for GAnalyticsProperties {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Tool for GAnalyticsProperties {
    fn name(&self) -> &str {
        "ganalytics_properties"
    }

    fn description(&self) -> &str {
        "List the Google Analytics 4 properties (account + property id + display name) the connected Google account can see. Use first to find the propertyId for ganalytics_report. Read-only."
    }

    fn schema(&self) -> Value {
        schema_of(&[], &[])
    }

    async fn execute(&self, _args: Value) -> Result<Value, ToolError> {
        let properties = self.conn.list_properties().await?;
        Ok(serde_json::json!({
            "properties": properties.iter().map(|p| serde_json::json!({
                "accountId": p.account_id,
                "accountName": p.account_name,
                "propertyId": p.property_id,
                "displayName": p.display_name,
            })).collect::<Vec<_>>(),
        }))
    }
}

// ---------------- ganalytics_report ----------------

pub struct GAnalyticsReport {
    pub conn: GAnalyticsConnector,
}

impl GAnalyticsReport {
    pub fn new() -> Self {
        Self {
            conn: GAnalyticsConnector::new(),
        }
    }
}

impl Default for GAnalyticsReport {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Tool for GAnalyticsReport {
    fn name(&self) -> &str {
        "ganalytics_report"
    }

    fn description(&self) -> &str {
        "Run a Google Analytics 4 report for one property: sessions, total users, screen page views and key events grouped by date (default), channel, country, device or page path, for a YYYY-MM-DD date range. With compare=true it also pulls the previous equal-length period and flags rows whose sessions or total users moved by 20% or more (moved=true). Read-only; GA4 data lags 24-48 hours and grouped rows never sum exactly to the property total. keyEvents is 0 when no events are marked as key events; date values come back as YYYYMMDD."
    }

    fn schema(&self) -> Value {
        schema_of(
            &[
                ("property_id", "string", "GA4 property id, e.g. '123456789' or 'properties/123456789' (from ganalytics_properties)"),
                ("start_date", "string", "Start date, YYYY-MM-DD"),
                ("end_date", "string", "End date, YYYY-MM-DD"),
                ("dimensions", "array", "Dimensions to group by (default [\"date\"]); up to 3 of: date, sessionDefaultChannelGroup, country, deviceCategory, pagePath"),
                ("metrics", "array", "Metrics to return (default [\"sessions\", \"totalUsers\", \"screenPageViews\", \"keyEvents\"]); any of: sessions, totalUsers, screenPageViews, keyEvents"),
                ("row_limit", "integer", "Max rows to return (default 25, max 100)"),
                ("compare", "boolean", "Also pull the previous equal-length period and flag rows whose sessions or total users moved >= 20% (default false)"),
            ],
            &["property_id", "start_date", "end_date"],
        )
    }

    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let property_id = normalize_property_id(&req_str(&args, "property_id")?)?;
        let start = parse_date(&req_str(&args, "start_date")?)?;
        let end = parse_date(&req_str(&args, "end_date")?)?;
        if start > end {
            return Err(ToolError::InvalidArgs(format!(
                "start_date {start} is after end_date {end}"
            )));
        }
        let dimensions = match args.get("dimensions") {
            None => vec!["date".to_string()],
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
        let metrics: Vec<String> = match args.get("metrics") {
            None => DEFAULT_METRICS.iter().map(|m| m.to_string()).collect(),
            Some(Value::Array(a)) => a
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect(),
            Some(_) => {
                return Err(ToolError::InvalidArgs(
                    "metrics must be an array of strings".to_string(),
                ));
            }
        };
        let metrics = validate_metrics(&metrics)?;
        let row_limit = opt_u64(&args, "row_limit", DEFAULT_ROW_LIMIT).clamp(1, MAX_ROW_LIMIT);
        let compare = opt_bool(&args, "compare", false);

        let rows = self
            .conn
            .run_report(&property_id, start, end, &dimensions, &metrics, row_limit)
            .await?;
        let totals: Vec<(String, f64)> = metrics
            .iter()
            .enumerate()
            .map(|(i, m)| {
                (
                    m.clone(),
                    rows.iter().map(|r| r.values.get(i).copied().unwrap_or(0.0)).sum(),
                )
            })
            .collect();
        let totals_json: serde_json::Map<String, Value> = totals
            .iter()
            .map(|(m, v)| (m.clone(), serde_json::json!(v)))
            .collect();

        if !compare {
            return Ok(serde_json::json!({
                "property_id": property_id,
                "start_date": start.format("%Y-%m-%d").to_string(),
                "end_date": end.format("%Y-%m-%d").to_string(),
                "dimensions": dimensions,
                "metrics": metrics,
                "rows": rows.iter().map(|r| {
                    let mut obj = serde_json::json!({ "keys": r.keys });
                    for (i, m) in metrics.iter().enumerate() {
                        obj[m.as_str()] = serde_json::json!(r.values.get(i).copied().unwrap_or(0.0));
                    }
                    obj
                }).collect::<Vec<_>>(),
                "totals": totals_json,
            }));
        }

        let (prev_start, prev_end) = previous_period(start, end);
        let prev_rows = self
            .conn
            .run_report(&property_id, prev_start, prev_end, &dimensions, &metrics, row_limit)
            .await?;
        let prev_totals: serde_json::Map<String, Value> = metrics
            .iter()
            .enumerate()
            .map(|(i, m)| {
                (
                    m.clone(),
                    serde_json::json!(
                        prev_rows
                            .iter()
                            .map(|r| r.values.get(i).copied().unwrap_or(0.0))
                            .sum::<f64>()
                    ),
                )
            })
            .collect();
        Ok(serde_json::json!({
            "property_id": property_id,
            "start_date": start.format("%Y-%m-%d").to_string(),
            "end_date": end.format("%Y-%m-%d").to_string(),
            "dimensions": dimensions,
            "metrics": metrics,
            "rows": join_compare(rows, prev_rows, &metrics),
            "totals": totals_json,
            "compared_with": {
                "start_date": prev_start.format("%Y-%m-%d").to_string(),
                "end_date": prev_end.format("%Y-%m-%d").to_string(),
                "totals": prev_totals,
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

    /// Point DIAS_HOME at an empty temp dir so token lookups see "not
    /// connected" deterministically.
    fn isolated_home() -> (tempfile::TempDir, EnvGuard) {
        let dir = tempfile::tempdir().expect("tempdir");
        let guard = EnvGuard::set(&[("DIAS_HOME", dir.path().to_str().unwrap())]);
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

    const PROPERTIES_FIXTURE: &str = r#"{"accountSummaries":[
      {"name":"accountSummaries/1000","account":"accounts/1000","displayName":"Acme Corp",
       "propertySummaries":[
         {"property":"properties/123456789","displayName":"Acme Website"},
         {"property":"properties/987654321","displayName":"Acme App"}]},
      {"name":"accountSummaries/2000","account":"accounts/2000","displayName":"Side Project",
       "propertySummaries":[
         {"property":"properties/555555555","displayName":"Blog"}]}
    ]}"#;

    const REPORT_FIXTURE: &str = r#"{
      "dimensionHeaders":[{"name":"date"}],
      "metricHeaders":[
        {"name":"sessions","type":"TYPE_INTEGER"},
        {"name":"totalUsers","type":"TYPE_INTEGER"},
        {"name":"screenPageViews","type":"TYPE_INTEGER"},
        {"name":"keyEvents","type":"TYPE_INTEGER"}],
      "rows":[
        {"dimensionValues":[{"value":"20261113"}],
         "metricValues":[{"value":"120"},{"value":"95"},{"value":"340"},{"value":"8"}]},
        {"dimensionValues":[{"value":"20261114"}],
         "metricValues":[{"value":"40"},{"value":"35"},{"value":"110"},{"value":"2"}]}
      ],
      "rowCount":2}"#;

    const REPORT_PREV_FIXTURE: &str = r#"{
      "dimensionHeaders":[{"name":"date"}],
      "metricHeaders":[
        {"name":"sessions","type":"TYPE_INTEGER"},
        {"name":"totalUsers","type":"TYPE_INTEGER"},
        {"name":"screenPageViews","type":"TYPE_INTEGER"},
        {"name":"keyEvents","type":"TYPE_INTEGER"}],
      "rows":[
        {"dimensionValues":[{"value":"20261106"}],
         "metricValues":[{"value":"100"},{"value":"90"},{"value":"300"},{"value":"7"}]},
        {"dimensionValues":[{"value":"20261107"}],
         "metricValues":[{"value":"60"},{"value":"50"},{"value":"150"},{"value":"3"}]}
      ],
      "rowCount":2}"#;

    fn default_metrics() -> Vec<String> {
        DEFAULT_METRICS.iter().map(|m| m.to_string()).collect()
    }

    #[test]
    fn connector_identity() {
        let c = GAnalyticsConnector::new();
        assert_eq!(c.id(), "ganalytics");
        assert_eq!(c.name(), "Google Analytics");
        assert_eq!(c.auth_kind(), "oauth2");
        assert!(!c.description().is_empty());
        assert!(c.description().contains("Read-only"));
    }

    #[tokio::test]
    async fn connect_url_contains_scope_and_client_id() {
        let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
        let _guard = EnvGuard::set(&[("DIAS_GOOGLE_CLIENT_ID", "test-client-id-123")]);
        let url = GAnalyticsConnector::new()
            .connect_url()
            .expect("connect_url with env client id");
        assert!(url.starts_with("https://accounts.google.com/o/oauth2/v2/auth?"));
        assert!(url.contains("client_id=test-client-id-123"), "url={url}");
        assert!(url.contains("response_type=code"));
        assert!(url.contains("access_type=offline"));
        assert!(url.contains("prompt=consent"));
        // Read-only scope only — never the write scope.
        assert!(url.contains("analytics.readonly"), "url={url}");
        assert!(!url.contains("analytics.edit"), "url={url}");
        assert!(
            url.contains(&urlencode(
                "http://localhost:18080/api/connectors/ganalytics/callback"
            )),
            "url={url}"
        );
    }

    #[tokio::test]
    async fn connect_url_errors_without_client_id() {
        let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
        let (_dir, _home) = isolated_home(); // no token file to fall back to
        let _guard = EnvGuard::unset(&["DIAS_GOOGLE_CLIENT_ID"]);
        let err = GAnalyticsConnector::new().connect_url().unwrap_err();
        assert!(err.contains("DIAS_GOOGLE_CLIENT_ID"), "err={err}");
    }

    #[tokio::test]
    async fn oauth_authorize_url_uses_dynamic_redirect() {
        let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
        let (_dir, _home) = isolated_home();
        let _guard = EnvGuard::set(&[("DIAS_GOOGLE_CLIENT_ID", "test-client-id-123")]);
        let redirect = "http://127.0.0.1:9999/api/connectors/ganalytics/oauth/callback";
        let state = "0123456789abcdef0123456789abcdef";
        let url = GAnalyticsConnector::new()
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
        GAnalyticsConnector::new().register_tools(&mut reg);
        for name in ["ganalytics_properties", "ganalytics_report"] {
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
        assert_eq!(reg.tools_in_toolset("ganalytics").len(), 2);
    }

    #[test]
    fn parse_properties_reads_summaries() {
        let body: Value = serde_json::from_str(PROPERTIES_FIXTURE).unwrap();
        let props = parse_properties(&body);
        assert_eq!(props.len(), 3);
        assert_eq!(props[0].account_id, "1000");
        assert_eq!(props[0].account_name, "Acme Corp");
        assert_eq!(props[0].property_id, "123456789");
        assert_eq!(props[0].display_name, "Acme Website");
        assert_eq!(props[1].property_id, "987654321");
        assert_eq!(props[2].account_id, "2000");
        assert_eq!(props[2].property_id, "555555555");
        assert_eq!(parse_properties(&serde_json::json!({})).len(), 0);
    }

    #[test]
    fn parse_report_rows_reads_string_values() {
        let body: Value = serde_json::from_str(REPORT_FIXTURE).unwrap();
        let rows = parse_report_rows(&body);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].keys, vec!["20261113"]);
        assert_eq!(rows[0].values, vec![120.0, 95.0, 340.0, 8.0]);
        assert_eq!(rows[1].values, vec![40.0, 35.0, 110.0, 2.0]);
        assert_eq!(parse_report_rows(&serde_json::json!({})).len(), 0);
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
    fn normalize_property_id_accepts_both_forms() {
        assert_eq!(normalize_property_id("123456789").unwrap(), "123456789");
        assert_eq!(
            normalize_property_id("properties/123456789").unwrap(),
            "123456789"
        );
        assert_eq!(normalize_property_id("  123456789  ").unwrap(), "123456789");
        assert!(normalize_property_id("").is_err());
        assert!(normalize_property_id("properties/").is_err());
        assert!(normalize_property_id("abc").is_err());
    }

    #[test]
    fn validate_dimensions_accepts_allowlist_only() {
        assert!(validate_dimensions(&["date".to_string()]).is_ok());
        assert!(validate_dimensions(&["country".to_string(), "deviceCategory".to_string()]).is_ok());
        // The old name does not exist in the Data API schema.
        assert!(validate_dimensions(&["sessionDefaultChannel".to_string()]).is_err());
        assert!(validate_dimensions(&["sessionDefaultChannelGroup".to_string()]).is_ok());
        assert!(validate_dimensions(&["foo".to_string()]).is_err());
        assert!(validate_dimensions(&[]).is_err());
        assert!(validate_dimensions(&[
            "date".to_string(),
            "country".to_string(),
            "deviceCategory".to_string(),
            "pagePath".to_string(),
        ])
        .is_err());
    }

    #[test]
    fn validate_metrics_accepts_allowlist_only() {
        assert!(validate_metrics(&["sessions".to_string()]).is_ok());
        assert!(validate_metrics(&default_metrics()).is_ok());
        // The pre-2024 name for key events is not a Data API metric.
        assert!(validate_metrics(&["conversions".to_string()]).is_err());
        assert!(validate_metrics(&["keyEvents".to_string()]).is_ok());
        assert!(validate_metrics(&["foo".to_string()]).is_err());
        assert!(validate_metrics(&[]).is_err());
    }

    #[test]
    fn join_compare_flags_20_percent_moves() {
        let metrics = default_metrics();
        let current: Vec<ReportRow> =
            parse_report_rows(&serde_json::from_str(REPORT_FIXTURE).unwrap());
        let prev: Vec<ReportRow> =
            parse_report_rows(&serde_json::from_str(REPORT_PREV_FIXTURE).unwrap());
        // Keys differ between fixtures (different dates), so join on the
        // same fixture to exercise the flag logic on matching keys.
        let joined = join_compare(current.clone(), prev.clone(), &metrics);
        // No key overlap: prev is null, not moved.
        assert_eq!(joined[0]["sessions_prev"], Value::Null);
        assert_eq!(joined[0]["moved"], serde_json::json!(false));

        let joined = join_compare(current.clone(), current.clone(), &metrics);
        assert_eq!(joined[0]["sessions_prev"], serde_json::json!(120.0));
        assert_eq!(joined[0]["sessions_change_pct"], serde_json::json!(0.0));
        assert_eq!(joined[0]["moved"], serde_json::json!(false));

        // 100 -> 120 sessions = +20% exactly -> moved; totalUsers decides too.
        let cur = vec![ReportRow {
            keys: vec!["20261113".to_string()],
            values: vec![120.0, 95.0, 340.0, 8.0],
        }];
        let prv = vec![ReportRow {
            keys: vec!["20261113".to_string()],
            values: vec![100.0, 90.0, 300.0, 7.0],
        }];
        let joined = join_compare(cur, prv, &metrics);
        assert_eq!(joined[0]["sessions_prev"], serde_json::json!(100.0));
        assert_eq!(joined[0]["sessions_change_pct"], serde_json::json!(20.0));
        assert_eq!(joined[0]["moved"], serde_json::json!(true));
        // Only keyEvents moves, sessions/users flat -> not moved.
        let cur = vec![ReportRow {
            keys: vec!["20261113".to_string()],
            values: vec![100.0, 90.0, 300.0, 14.0],
        }];
        let prv = vec![ReportRow {
            keys: vec!["20261113".to_string()],
            values: vec![100.0, 90.0, 300.0, 7.0],
        }];
        let joined = join_compare(cur, prv, &metrics);
        assert_eq!(joined[0]["keyEvents_change_pct"], serde_json::json!(100.0));
        assert_eq!(joined[0]["moved"], serde_json::json!(false));
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn tools_degrade_honestly_when_not_connected() {
        let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
        let (_dir, _home) = isolated_home();

        let err = GAnalyticsProperties::new()
            .execute(serde_json::json!({}))
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::Other(_)), "err={err}");
        assert!(err.to_string().contains("not connected"), "err={err}");

        let err = GAnalyticsReport::new()
            .execute(serde_json::json!({
                "property_id": "123456789",
                "start_date": "2026-11-13",
                "end_date": "2026-11-19",
            }))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("not connected"), "err={err}");
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn properties_tool_lists_from_mock() {
        let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
        let (_dir, _home) = isolated_home();
        save_test_token().await;
        let (base, handle) = mock_server(vec![(200, PROPERTIES_FIXTURE)]).await;
        let conn = GAnalyticsConnector::with_api_base(base);
        let props = conn.list_properties().await.expect("list_properties");
        assert_eq!(props.len(), 3);
        assert_eq!(props[0].property_id, "123456789");
        let reqs = handle.await.expect("mock done");
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].0, "GET");
        assert!(reqs[0].1.starts_with("/accountSummaries"), "path={}", reqs[0].1);
        assert!(
            !reqs[0].2.contains("ya29.test"),
            "token must not be in the request body"
        );
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn report_tool_posts_run_report_and_compares() {
        let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
        let (_dir, _home) = isolated_home();
        save_test_token().await;
        let (base, handle) = mock_server(vec![
            (200, REPORT_FIXTURE),
            (200, REPORT_PREV_FIXTURE),
        ])
        .await;
        // Drive the whole tool (arg parsing, both period calls, the join)
        // against the mock through an injected API base.
        let tool = GAnalyticsReport {
            conn: GAnalyticsConnector::with_api_base(base),
        };
        let out = tool
            .execute(serde_json::json!({
                "property_id": "properties/123456789",
                "start_date": "2026-11-13",
                "end_date": "2026-11-14",
                "compare": true,
            }))
            .await
            .expect("report tool with compare");
        let rows = out["rows"].as_array().expect("rows array");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["keys"], serde_json::json!(["20261113"]));
        assert_eq!(rows[0]["sessions"], serde_json::json!(120.0));
        assert_eq!(rows[0]["totalUsers"], serde_json::json!(95.0));
        assert_eq!(rows[0]["sessions_prev"], Value::Null);
        assert_eq!(rows[0]["moved"], serde_json::json!(false));
        assert_eq!(out["totals"]["sessions"], serde_json::json!(160.0));
        assert_eq!(out["totals"]["totalUsers"], serde_json::json!(130.0));
        assert_eq!(out["compared_with"]["start_date"], serde_json::json!("2026-11-11"));
        assert_eq!(out["compared_with"]["end_date"], serde_json::json!("2026-11-12"));
        assert_eq!(
            out["compared_with"]["totals"]["sessions"],
            serde_json::json!(160.0)
        );
        let reqs = handle.await.expect("mock done");
        assert_eq!(reqs.len(), 2);
        for (method, path, body) in &reqs {
            assert_eq!(method, "POST");
            assert!(path.contains("/properties/123456789:runReport"), "path={path}");
            let parsed: Value = serde_json::from_str(body).expect("request body is JSON");
            assert_eq!(parsed["dimensions"], serde_json::json!([{"name": "date"}]));
            assert_eq!(
                parsed["metrics"],
                serde_json::json!([
                    {"name": "sessions"},
                    {"name": "totalUsers"},
                    {"name": "screenPageViews"},
                    {"name": "keyEvents"}
                ])
            );
            assert_eq!(parsed["limit"], serde_json::json!("25"));
        }
        // Current period first, previous period second.
        let first: Value = serde_json::from_str(&reqs[0].2).unwrap();
        assert_eq!(
            first["dateRanges"],
            serde_json::json!([{"startDate": "2026-11-13", "endDate": "2026-11-14"}])
        );
        let second: Value = serde_json::from_str(&reqs[1].2).unwrap();
        assert_eq!(
            second["dateRanges"],
            serde_json::json!([{"startDate": "2026-11-11", "endDate": "2026-11-12"}])
        );
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn report_tool_rejects_bad_dates_dimensions_and_metrics() {
        let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
        let (_dir, _home) = isolated_home();
        save_test_token().await;
        // Bad date format — no HTTP call is made.
        let err = GAnalyticsReport::new()
            .execute(serde_json::json!({
                "property_id": "123456789",
                "start_date": "13-11-2026",
                "end_date": "2026-11-19",
            }))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("YYYY-MM-DD"), "err={err}");
        // Start after end.
        let err = GAnalyticsReport::new()
            .execute(serde_json::json!({
                "property_id": "123456789",
                "start_date": "2026-11-19",
                "end_date": "2026-11-13",
            }))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("after end_date"), "err={err}");
        // Bad property id.
        let err = GAnalyticsReport::new()
            .execute(serde_json::json!({
                "property_id": "not-a-number",
                "start_date": "2026-11-13",
                "end_date": "2026-11-19",
            }))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("invalid property id"), "err={err}");
        // Unknown dimension.
        let err = GAnalyticsReport::new()
            .execute(serde_json::json!({
                "property_id": "123456789",
                "start_date": "2026-11-13",
                "end_date": "2026-11-19",
                "dimensions": ["sessionDefaultChannel"],
            }))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("unsupported dimension"), "err={err}");
        // Retired metric name.
        let err = GAnalyticsReport::new()
            .execute(serde_json::json!({
                "property_id": "123456789",
                "start_date": "2026-11-13",
                "end_date": "2026-11-19",
                "metrics": ["conversions"],
            }))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("unsupported metric"), "err={err}");
    }
}
