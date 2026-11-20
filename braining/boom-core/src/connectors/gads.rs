//! Google Ads connector — read-only ad accounts + GAQL campaign reports.
//!
//! Wraps the Google Ads API v26 (`googleads.googleapis.com/v26`) for
//! reporting and account listing. Auth is standard Google OAuth2
//! (authorization-code flow with offline access), the same mechanism as
//! the Gmail / Analytics / Search Console connectors: the user opens the
//! URL from [`Connector::connect_url`], authorizes the app in the browser,
//! then pastes the authorization `code` back into Boom
//! (`exchange_code`).
//!
//! The token lives in `$BOOM_HOME/connectors/gads.json` (mode 0600),
//! written atomically by the `super::` token helpers. Tokens are never
//! logged. The OAuth client is the user's own Google Cloud client
//! (`BOOM_GOOGLE_CLIENT_ID` / `BOOM_GOOGLE_CLIENT_SECRET` env vars, or the
//! UI-saved config) — exactly like Gmail/Calendar/Drive/Analytics/Search
//! Console.
//!
//! OAuth scope (Google publishes exactly one scope for the whole Ads API,
//! and no read-only variant exists):
//!   * `https://www.googleapis.com/auth/adwords`
//!
//! Read-only is therefore enforced by this connector, not by the scope:
//! the only API calls in this file are `customers:listAccessibleCustomers`
//! and `GoogleAdsService.Search` (GAQL `SELECT` only). No mutate endpoint
//! is called anywhere here, so the connector can never change a campaign,
//! a bid, or a budget — even though the token technically carries the
//! full Ads scope. The real ceiling on what the account can do is the
//! Google Ads access level of the signed-in user (Read-only / Standard /
//! Admin in the Ads UI), which Google enforces server-side.
//!
//! Developer tokens were sunset by Google on 2026-09-09: access levels
//! now belong to the Google Cloud project that owns the OAuth client
//! (Test: test accounts only, 15,000 ops/day, automatic; Explorer:
//! production accounts, 2,880 ops/day, usually auto-approved; Basic:
//! 15,000 ops/day after brand verification; Standard: unlimited after a
//! manual audit). No `developer-token` header is sent — Google ignores it
//! now and will reject it in a future major version. (Google's own REST
//! auth page still says a developer token is required; that text is stale
//! next to the sunset page, which is the authority here.)
//!
//! Tools:
//!   * `gads_accounts` — list the ad accounts (customer ids) the
//!     connected Google account can access.
//!   * `gads_report` — cost / clicks / impressions / conversions / CTR /
//!     average CPC grouped by date (default), campaign, device or ad
//!     group, for a date range; with `compare: true` it also pulls the
//!     previous equal-length period and flags rows whose cost or clicks
//!     moved by >= 20% (the "Monday Website Check" shape).
//!
//! Money comes back from the API in micros (`cost_micros`); the tools
//! convert to currency units (`cost` = micros / 1,000,000) and likewise
//! for `average_cpc`, so a bot never mistakes micros for currency. `ctr`
//! is a ratio (0.05 = 5%). Conversions keep arriving for days after the
//! click, so recent rows move as Google attributes them.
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
const CONNECTOR_ID: &str = "gads";

const OAUTH_AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const OAUTH_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
/// Latest API version (v26.2, 2026-11-11). The REST surface is versioned
/// per major release; minor releases add fields without breaking the
/// major-version paths used here.
const ADS_API_BASE: &str = "https://googleads.googleapis.com/v26";

/// Documented redirect URI. The code is pasted manually into `exchange_code`
/// until a local callback server exists.
const REDIRECT_URI: &str = "http://localhost:18080/api/connectors/gads/callback";

/// The single OAuth scope Google publishes for the Google Ads API. There
/// is no read-only Ads scope; read-only is enforced by only ever calling
/// the list + search endpoints (see the module docs).
const SCOPES: &str = "https://www.googleapis.com/auth/adwords";

/// Every HTTP call (OAuth + Ads API) gets this deadline.
const HTTP_TIMEOUT: Duration = Duration::from_secs(30);

/// Refresh a bit early so a call started just before expiry still succeeds.
const EXPIRY_SKEW_SECS: i64 = 60;

/// Honest-degrade message returned by every tool while not connected.
pub const NOT_CONNECTED_MSG: &str =
    "google ads is not connected — open Settings → Connectors to connect";

/// Dimensions the report query accepts. `campaign` is the campaign name;
/// `ad_group` is the ad group name (a cross-resource GAQL select from
/// `campaign` — valid because ad groups belong to campaigns).
const ALLOWED_DIMENSIONS: [&str; 4] = ["date", "campaign", "device", "ad_group"];

/// Metrics the report query accepts. `cost` and `average_cpc` are reported
/// in currency units (API micros / 1,000,000); `ctr` is a ratio.
const ALLOWED_METRICS: [&str; 6] = [
    "cost",
    "clicks",
    "impressions",
    "conversions",
    "ctr",
    "average_cpc",
];

/// Default metrics when the caller does not specify any.
const DEFAULT_METRICS: [&str; 4] = ["cost", "clicks", "impressions", "conversions"];

/// Default / maximum rows a single tool call returns (the API pages beyond
/// this; the cap keeps one call from flooding the turn context).
const DEFAULT_ROW_LIMIT: u64 = 25;
const MAX_ROW_LIMIT: u64 = 100;

/// A row whose cost or clicks moved by at least this much versus the
/// previous period is flagged `moved: true` in compare mode.
const MOVE_THRESHOLD_PCT: f64 = 20.0;

/// Metrics whose movement decides the `moved` flag. When the caller asks
/// for neither, any requested metric moving >= 20% flags the row.
const MOVE_METRICS: [&str; 2] = ["cost", "clicks"];

/// Micros per unit of currency (USD 1.00 = 1,000,000 micros).
const MICROS_PER_UNIT: f64 = 1_000_000.0;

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
// Pure parsing / date / GAQL helpers (unit-testable without network)
// ---------------------------------------------------------------------------

/// One Google Ads account from `GET /v26/customers:listAccessibleCustomers`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdAccount {
    pub customer_id: String,
}

/// Parse the `resourceNames` (`customers/<id>`) of a
/// `listAccessibleCustomers` response. Unknown/missing fields degrade to
/// an empty list rather than failing the whole call.
pub fn parse_accounts(body: &Value) -> Vec<AdAccount> {
    body.get("resourceNames")
        .and_then(Value::as_array)
        .map(|names| {
            names
                .iter()
                .filter_map(Value::as_str)
                .filter_map(|n| {
                    n.strip_prefix("customers/")
                        .filter(|id| !id.is_empty())
                        .map(|id| AdAccount {
                            customer_id: id.to_string(),
                        })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Accept a bare customer id ("1234567890"), a hyphenated id
/// ("123-456-7890", as shown in the Ads UI), or a resource name
/// ("customers/1234567890"); anything else is rejected with a clear error.
/// Google Ads customer ids are 10 digits.
pub fn normalize_customer_id(raw: &str) -> Result<String, ToolError> {
    let trimmed = raw.trim();
    let bare = trimmed.strip_prefix("customers/").unwrap_or(trimmed);
    let digits: String = bare.chars().filter(|c| *c != '-').collect();
    if digits.len() == 10 && digits.chars().all(|c| c.is_ascii_digit()) {
        Ok(digits)
    } else {
        Err(ToolError::InvalidArgs(format!(
            "invalid customer id '{raw}' — use the 10-digit id from gads_accounts (e.g. '1234567890')"
        )))
    }
}

/// The GAQL field for a report dimension.
pub fn dimension_field(dimension: &str) -> &'static str {
    match dimension {
        "date" => "segments.date",
        "campaign" => "campaign.name",
        "device" => "segments.device",
        "ad_group" => "ad_group.name",
        _ => unreachable!("dimension validated by validate_dimensions"),
    }
}

/// The GAQL field for a report metric.
pub fn metric_field(metric: &str) -> &'static str {
    match metric {
        "cost" => "metrics.cost_micros",
        "clicks" => "metrics.clicks",
        "impressions" => "metrics.impressions",
        "conversions" => "metrics.conversions",
        "ctr" => "metrics.ctr",
        "average_cpc" => "metrics.average_cpc",
        _ => unreachable!("metric validated by validate_metrics"),
    }
}

/// The JSON field name for a metric inside a `Search` response row's
/// `metrics` object (REST returns camelCase).
pub fn metric_json_field(metric: &str) -> &'static str {
    match metric {
        "cost" => "costMicros",
        "clicks" => "clicks",
        "impressions" => "impressions",
        "conversions" => "conversions",
        "ctr" => "ctr",
        "average_cpc" => "averageCpc",
        _ => unreachable!("metric validated by validate_metrics"),
    }
}

/// Build the GAQL query for a campaign report over `[start, end]` grouped
/// by `dimensions` with `metrics`. `segments.date` always carries the
/// date filter (the API requires it when the segment is selected).
pub fn build_gaql(
    start: NaiveDate,
    end: NaiveDate,
    dimensions: &[String],
    metrics: &[String],
) -> String {
    let mut fields: Vec<&str> = dimensions.iter().map(|d| dimension_field(d)).collect();
    fields.extend(metrics.iter().map(|m| metric_field(m)));
    format!(
        "SELECT {} FROM campaign WHERE segments.date BETWEEN '{}' AND '{}'",
        fields.join(", "),
        start.format("%Y-%m-%d"),
        end.format("%Y-%m-%d"),
    )
}

/// Read a JSON number that may arrive as a string ("123", "45.6") or a
/// native number; unparsable values degrade to 0.0 rather than failing the
/// whole report.
pub fn as_f64(v: &Value) -> f64 {
    match v {
        Value::Number(n) => n.as_f64().unwrap_or(0.0),
        Value::String(s) => s.parse::<f64>().unwrap_or(0.0),
        _ => 0.0,
    }
}

/// One row of a `GoogleAdsService.Search` response. `values` are aligned
/// with the metrics requested, in request order, already converted to the
/// tool's units (`cost` / `average_cpc` in currency units, `ctr` as a
/// ratio).
#[derive(Debug, Clone, PartialEq)]
pub struct ReportRow {
    pub keys: Vec<String>,
    pub values: Vec<f64>,
}

/// Parse the `results` of a `Search` response for the requested dimensions
/// and metrics. Rows missing a dimension value get an empty string for
/// that key; missing metrics degrade to 0.0.
pub fn parse_report_rows(body: &Value, dimensions: &[String], metrics: &[String]) -> Vec<ReportRow> {
    body.get("results")
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .map(|r| {
                    let keys = dimensions
                        .iter()
                        .map(|d| match d.as_str() {
                            "date" => r
                                .get("segments")
                                .and_then(|s| s.get("date"))
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string(),
                            "campaign" => r
                                .get("campaign")
                                .and_then(|c| c.get("name"))
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string(),
                            "device" => r
                                .get("segments")
                                .and_then(|s| s.get("device"))
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string(),
                            "ad_group" => r
                                .get("adGroup")
                                .and_then(|g| g.get("name"))
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string(),
                            _ => String::new(),
                        })
                        .collect();
                    let values = metrics
                        .iter()
                        .map(|m| {
                            let raw = r
                                .get("metrics")
                                .and_then(|mt| mt.get(metric_json_field(m)))
                                .map(as_f64)
                                .unwrap_or(0.0);
                            // Money metrics arrive in micros.
                            if m == "cost" || m == "average_cpc" {
                                raw / MICROS_PER_UNIT
                            } else {
                                raw
                            }
                        })
                        .collect();
                    ReportRow { keys, values }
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
/// `moved` flag (|Δcost| or |Δclicks| >= 20% when either is requested,
/// otherwise any requested metric >= 20%). Rows only in the previous
/// period are dropped — the report is about the current period.
pub fn join_compare(
    current: Vec<ReportRow>,
    prev: Vec<ReportRow>,
    metrics: &[String],
) -> Vec<Value> {
    use std::collections::HashMap;
    let prev_by_key: HashMap<Vec<String>, &ReportRow> =
        prev.iter().map(|r| (r.keys.clone(), r)).collect();
    // Which metric positions decide `moved`: cost/clicks when present,
    // otherwise every requested metric.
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

/// Google Ads connector. Holds no secret: the token is reloaded from the
/// token file on every call, so `exchange_code`/`disconnect` take effect
/// immediately. The API base is injectable so tests can drive a local mock
/// server.
#[derive(Clone)]
pub struct GAdsConnector {
    api_base: String,
}

impl GAdsConnector {
    /// Production constructor: real Google Ads API v26, token from `$BOOM_HOME`.
    pub fn new() -> Self {
        Self::with_api_base(ADS_API_BASE)
    }

    /// Constructor with an explicit API base — tests drive a local mock
    /// server through this.
    pub fn with_api_base(api_base: impl Into<String>) -> Self {
        Self {
            api_base: api_base.into().trim_end_matches('/').to_string(),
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
                "ads access token expired and no refresh token is stored — reconnect via Settings → Connectors".to_string(),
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
            ToolError::Other(format!("failed saving refreshed ads token: {e}"))
        })?;
        Ok(access)
    }

    /// GET an Ads API URL, retrying once with a forced refresh on 401.
    /// `login_customer_id` is sent as the `login-customer-id` header when
    /// the caller manages the account through a manager account.
    async fn api_get(
        &self,
        url: &str,
        login_customer_id: Option<&str>,
    ) -> Result<Value, ToolError> {
        let token = self.access_token().await?;
        match self.get_with(&token, url, login_customer_id).await {
            Err(ToolError::Http(ref e)) if e.contains("401") => {
                let tok = load_token(CONNECTOR_ID)
                    .ok_or_else(|| ToolError::Other(NOT_CONNECTED_MSG.to_string()))?;
                let fresh = self.refresh(&tok).await?;
                self.get_with(&fresh, url, login_customer_id).await
            }
            other => other,
        }
    }

    async fn get_with(
        &self,
        token: &str,
        url: &str,
        login_customer_id: Option<&str>,
    ) -> Result<Value, ToolError> {
        let mut req = http_client(HTTP_TIMEOUT).get(url).bearer_auth(token);
        if let Some(login_id) = login_customer_id {
            req = req.header("login-customer-id", login_id);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| ToolError::Http(format!("ads request failed: {e}")))?;
        let status = resp.status();
        let json: Value = resp
            .json()
            .await
            .map_err(|e| ToolError::Http(format!("ads: bad JSON response: {e}")))?;
        if status == reqwest::StatusCode::UNAUTHORIZED {
            return Err(ToolError::Http(
                "401 Unauthorized from Google Ads API".into(),
            ));
        }
        if !status.is_success() {
            let msg = json
                .get("error")
                .and_then(|e| e.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("unknown Google Ads API error");
            return Err(ToolError::Http(format!(
                "ads API error (HTTP {}): {msg}",
                status.as_u16()
            )));
        }
        Ok(json)
    }

    /// POST an Ads API URL, retrying once with a forced refresh on 401.
    async fn api_post(
        &self,
        url: &str,
        payload: &Value,
        login_customer_id: Option<&str>,
    ) -> Result<Value, ToolError> {
        let token = self.access_token().await?;
        match self.post_with(&token, url, payload, login_customer_id).await {
            Err(ToolError::Http(ref e)) if e.contains("401") => {
                let tok = load_token(CONNECTOR_ID)
                    .ok_or_else(|| ToolError::Other(NOT_CONNECTED_MSG.to_string()))?;
                let fresh = self.refresh(&tok).await?;
                self.post_with(&fresh, url, payload, login_customer_id).await
            }
            other => other,
        }
    }

    async fn post_with(
        &self,
        token: &str,
        url: &str,
        payload: &Value,
        login_customer_id: Option<&str>,
    ) -> Result<Value, ToolError> {
        let mut req = http_client(HTTP_TIMEOUT)
            .post(url)
            .bearer_auth(token)
            .json(payload);
        if let Some(login_id) = login_customer_id {
            req = req.header("login-customer-id", login_id);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| ToolError::Http(format!("ads request failed: {e}")))?;
        let status = resp.status();
        let json: Value = resp.json().await.map_err(|e| {
            ToolError::Http(format!("ads: bad JSON response: {e}"))
        })?;
        if status == reqwest::StatusCode::UNAUTHORIZED {
            return Err(ToolError::Http(
                "401 Unauthorized from Google Ads API".into(),
            ));
        }
        if !status.is_success() {
            let msg = json
                .get("error")
                .and_then(|e| e.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("unknown Google Ads API error");
            return Err(ToolError::Http(format!(
                "ads API error (HTTP {}): {msg}",
                status.as_u16()
            )));
        }
        Ok(json)
    }

    /// List the ad accounts (customer ids) the connected Google account can
    /// access.
    pub async fn list_accounts(&self) -> Result<Vec<AdAccount>, ToolError> {
        let body = self
            .api_get(
                &format!("{}/customers:listAccessibleCustomers", self.api_base()),
                None,
            )
            .await?;
        Ok(parse_accounts(&body))
    }

    /// Run one GAQL campaign report over `[start, end]` grouped by
    /// `dimensions` with `metrics`, returning the parsed rows (values
    /// aligned with `metrics`, in request order). Only the first page
    /// (`pageSize` = `row_limit`) is returned.
    pub async fn run_report(
        &self,
        customer_id: &str,
        login_customer_id: Option<&str>,
        start: NaiveDate,
        end: NaiveDate,
        dimensions: &[String],
        metrics: &[String],
        row_limit: u64,
    ) -> Result<Vec<ReportRow>, ToolError> {
        let url = format!(
            "{}/customers/{customer_id}/googleAds:search",
            self.api_base(),
        );
        let query = build_gaql(start, end, dimensions, metrics);
        let payload = serde_json::json!({
            "query": query,
            "pageSize": row_limit.to_string(),
        });
        let body = self.api_post(&url, &payload, login_customer_id).await?;
        Ok(parse_report_rows(&body, dimensions, metrics))
    }
}

impl Default for GAdsConnector {
    fn default() -> Self {
        Self::new()
    }
}

/// Never print the token in logs or Debug output — the struct holds no token
/// at all, and this impl makes that a compile-time guarantee.
impl std::fmt::Debug for GAdsConnector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GAdsConnector")
            .field("api_base", &self.api_base)
            .field("connected", &self.is_connected())
            .field("access_token", &"<redacted>")
            .finish()
    }
}

#[async_trait]
impl Connector for GAdsConnector {
    fn id(&self) -> &'static str {
        CONNECTOR_ID
    }

    fn name(&self) -> &'static str {
        "Google Ads"
    }

    fn description(&self) -> &'static str {
        "Read-only Google Ads: list accessible ad accounts and run GAQL campaign reports (cost, clicks, impressions, conversions, CTR, average CPC) by date, campaign, device or ad group."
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
             from a Google Cloud OAuth 2.0 client ID with the Google Ads API enabled, then retry"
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
            .map_err(|e| format!("failed saving ads token: {e}"))?;
        Ok(())
    }

    fn disconnect(&mut self) -> Result<(), String> {
        delete_token(CONNECTOR_ID)
            .map_err(|e| format!("failed deleting ads token: {e}"))?;
        Ok(())
    }

    fn register_tools(&self, reg: &mut ToolRegistry) {
        // `self.clone()` shares no secret (the token is reloaded from the
        // file on every call), so the tools stay usable even if the
        // original connector handle is dropped.
        reg.register(
            "gads",
            GAdsAccounts {
                conn: self.clone(),
            },
        );
        reg.register(
            "gads",
            GAdsReport {
                conn: self.clone(),
            },
        );
    }
}

// ---------------------------------------------------------------------------
// Tools
// ---------------------------------------------------------------------------

// ---------------- gads_accounts ----------------

pub struct GAdsAccounts {
    pub conn: GAdsConnector,
}

impl GAdsAccounts {
    pub fn new() -> Self {
        Self {
            conn: GAdsConnector::new(),
        }
    }
}

impl Default for GAdsAccounts {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Tool for GAdsAccounts {
    fn name(&self) -> &str {
        "gads_accounts"
    }

    fn description(&self) -> &str {
        "List the Google Ads accounts (10-digit customer ids) the connected Google account can access. Use first to find the customerId for gads_report. Read-only."
    }

    fn schema(&self) -> Value {
        schema_of(&[], &[])
    }

    async fn execute(&self, _args: Value) -> Result<Value, ToolError> {
        let accounts = self.conn.list_accounts().await?;
        Ok(serde_json::json!({
            "accounts": accounts.iter().map(|a| serde_json::json!({
                "customerId": a.customer_id,
            })).collect::<Vec<_>>(),
        }))
    }
}

// ---------------- gads_report ----------------

pub struct GAdsReport {
    pub conn: GAdsConnector,
}

impl GAdsReport {
    pub fn new() -> Self {
        Self {
            conn: GAdsConnector::new(),
        }
    }
}

impl Default for GAdsReport {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Tool for GAdsReport {
    fn name(&self) -> &str {
        "gads_report"
    }

    fn description(&self) -> &str {
        "Run a Google Ads campaign report for one account: cost (currency units, not micros), clicks, impressions, conversions, CTR (ratio, 0.05 = 5%) and average CPC grouped by date (default), campaign, device or ad group, for a YYYY-MM-DD date range. With compare=true it also pulls the previous equal-length period and flags rows whose cost or clicks moved by 20% or more (moved=true). Read-only; only the first page of rows is returned (row_limit, max 100). Conversions keep arriving for days, so recent rows move as Google attributes them. If the account is managed through a manager account, pass its 10-digit id as login_customer_id."
    }

    fn schema(&self) -> Value {
        schema_of(
            &[
                ("customer_id", "string", "Google Ads customer id, e.g. '1234567890' (from gads_accounts; hyphens and 'customers/' prefix accepted)"),
                ("start_date", "string", "Start date, YYYY-MM-DD"),
                ("end_date", "string", "End date, YYYY-MM-DD"),
                ("dimensions", "array", "Dimensions to group by (default [\"date\"]); up to 3 of: date, campaign, device, ad_group"),
                ("metrics", "array", "Metrics to return (default [\"cost\", \"clicks\", \"impressions\", \"conversions\"]); any of: cost, clicks, impressions, conversions, ctr, average_cpc"),
                ("row_limit", "integer", "Max rows to return (default 25, max 100)"),
                ("compare", "boolean", "Also pull the previous equal-length period and flag rows whose cost or clicks moved >= 20% (default false)"),
                ("login_customer_id", "string", "Optional manager-account customer id (10 digits) when the account is reached through a manager account"),
            ],
            &["customer_id", "start_date", "end_date"],
        )
    }

    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let customer_id = normalize_customer_id(&req_str(&args, "customer_id")?)?;
        let start = parse_date(&req_str(&args, "start_date")?)?;
        let end = parse_date(&req_str(&args, "end_date")?)?;
        if start > end {
            return Err(ToolError::InvalidArgs(format!(
                "start_date {start} is after end_date {end}"
            )));
        }
        let login_customer_id = match args.get("login_customer_id") {
            None | Some(Value::Null) => None,
            Some(v) => Some(normalize_customer_id(v.as_str().ok_or_else(|| {
                ToolError::InvalidArgs("login_customer_id must be a string".to_string())
            })?)?),
        };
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
            .run_report(
                &customer_id,
                login_customer_id.as_deref(),
                start,
                end,
                &dimensions,
                &metrics,
                row_limit,
            )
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
                "customer_id": customer_id,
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
            .run_report(
                &customer_id,
                login_customer_id.as_deref(),
                prev_start,
                prev_end,
                &dimensions,
                &metrics,
                row_limit,
            )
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
            "customer_id": customer_id,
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

    /// Point BOOM_HOME at an empty temp dir so token lookups see "not
    /// connected" deterministically.
    fn isolated_home() -> (tempfile::TempDir, EnvGuard) {
        let dir = tempfile::tempdir().expect("tempdir");
        let guard = EnvGuard::set(&[("BOOM_HOME", dir.path().to_str().unwrap())]);
        (dir, guard)
    }

    /// Raw-TCP mock: serves queued (status, body) responses in order and
    /// captures each request's method, path, headers and body for assertion.
    async fn mock_server(
        responses: Vec<(u16, &'static str)>,
    ) -> (
        String,
        tokio::task::JoinHandle<Vec<(String, String, String, String)>>,
    ) {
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
                captured.push((
                    method,
                    path,
                    head_text.clone(),
                    String::from_utf8_lossy(&body_bytes).into_owned(),
                ));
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

    const ACCOUNTS_FIXTURE: &str = r#"{"resourceNames":[
      "customers/1234567890",
      "customers/9876543210"
    ]}"#;

    const REPORT_FIXTURE: &str = r#"{
      "results":[
        {"campaign":{"id":"111","name":"Brand Search"},
         "segments":{"date":"2026-11-13"},
         "metrics":{"costMicros":"120000000","clicks":"120","impressions":"3400","conversions":"8","ctr":0.035294,"averageCpc":"1000000"}},
        {"campaign":{"id":"222","name":"Generic Search"},
         "segments":{"date":"2026-11-14"},
         "metrics":{"costMicros":"40000000","clicks":"40","impressions":"1100","conversions":"2","ctr":0.036364,"averageCpc":"1000000"}}
      ],
      "fieldMask":"segments.date,campaign.name,metrics.cost_micros,metrics.clicks,metrics.impressions,metrics.conversions,metrics.ctr,metrics.average_cpc",
      "totalResultsCount":"2"}"#;

    const REPORT_PREV_FIXTURE: &str = r#"{
      "results":[
        {"campaign":{"id":"111","name":"Brand Search"},
         "segments":{"date":"2026-11-06"},
         "metrics":{"costMicros":"100000000","clicks":"100","impressions":"3000","conversions":"7","ctr":0.033333,"averageCpc":"1000000"}},
        {"campaign":{"id":"222","name":"Generic Search"},
         "segments":{"date":"2026-11-07"},
         "metrics":{"costMicros":"60000000","clicks":"60","impressions":"1500","conversions":"3","ctr":0.04,"averageCpc":"1000000"}}
      ],
      "totalResultsCount":"2"}"#;

    fn default_metrics() -> Vec<String> {
        DEFAULT_METRICS.iter().map(|m| m.to_string()).collect()
    }

    fn default_dimensions() -> Vec<String> {
        vec!["date".to_string()]
    }

    #[test]
    fn connector_identity() {
        let c = GAdsConnector::new();
        assert_eq!(c.id(), "gads");
        assert_eq!(c.name(), "Google Ads");
        assert_eq!(c.auth_kind(), "oauth2");
        assert!(!c.description().is_empty());
        assert!(c.description().contains("Read-only"));
    }

    #[tokio::test]
    async fn connect_url_contains_scope_and_client_id() {
        let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
        let _guard = EnvGuard::set(&[("BOOM_GOOGLE_CLIENT_ID", "test-client-id-123")]);
        let url = GAdsConnector::new()
            .connect_url()
            .expect("connect_url with env client id");
        assert!(url.starts_with("https://accounts.google.com/o/oauth2/v2/auth?"));
        assert!(url.contains("client_id=test-client-id-123"), "url={url}");
        assert!(url.contains("response_type=code"));
        assert!(url.contains("access_type=offline"));
        assert!(url.contains("prompt=consent"));
        // The Ads API's single scope — there is no read-only variant.
        assert!(url.contains("adwords"), "url={url}");
        assert!(
            url.contains(&urlencode(
                "http://localhost:18080/api/connectors/gads/callback"
            )),
            "url={url}"
        );
    }

    #[tokio::test]
    async fn connect_url_errors_without_client_id() {
        let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
        let (_dir, _home) = isolated_home(); // no token file to fall back to
        let _guard = EnvGuard::unset(&["BOOM_GOOGLE_CLIENT_ID"]);
        let err = GAdsConnector::new().connect_url().unwrap_err();
        assert!(err.contains("BOOM_GOOGLE_CLIENT_ID"), "err={err}");
    }

    #[tokio::test]
    async fn oauth_authorize_url_uses_dynamic_redirect() {
        let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
        let (_dir, _home) = isolated_home();
        let _guard = EnvGuard::set(&[("BOOM_GOOGLE_CLIENT_ID", "test-client-id-123")]);
        let redirect = "http://127.0.0.1:9999/api/connectors/gads/oauth/callback";
        let state = "0123456789abcdef0123456789abcdef";
        let url = GAdsConnector::new()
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
        GAdsConnector::new().register_tools(&mut reg);
        for name in ["gads_accounts", "gads_report"] {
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
        assert_eq!(reg.tools_in_toolset("gads").len(), 2);
    }

    #[test]
    fn parse_accounts_reads_resource_names() {
        let body: Value = serde_json::from_str(ACCOUNTS_FIXTURE).unwrap();
        let accounts = parse_accounts(&body);
        assert_eq!(accounts.len(), 2);
        assert_eq!(accounts[0].customer_id, "1234567890");
        assert_eq!(accounts[1].customer_id, "9876543210");
        assert_eq!(parse_accounts(&serde_json::json!({})).len(), 0);
    }

    #[test]
    fn normalize_customer_id_accepts_all_forms() {
        assert_eq!(normalize_customer_id("1234567890").unwrap(), "1234567890");
        assert_eq!(
            normalize_customer_id("123-456-7890").unwrap(),
            "1234567890"
        );
        assert_eq!(
            normalize_customer_id("customers/1234567890").unwrap(),
            "1234567890"
        );
        assert_eq!(
            normalize_customer_id("  1234567890  ").unwrap(),
            "1234567890"
        );
        assert!(normalize_customer_id("").is_err());
        assert!(normalize_customer_id("customers/").is_err());
        assert!(normalize_customer_id("12345").is_err());
        assert!(normalize_customer_id("12345678901").is_err());
        assert!(normalize_customer_id("abcdefghij").is_err());
    }

    #[test]
    fn build_gaql_selects_fields_and_date_filter() {
        let start = NaiveDate::from_ymd_opt(2026, 11, 13).unwrap();
        let end = NaiveDate::from_ymd_opt(2026, 11, 19).unwrap();
        let q = build_gaql(
            start,
            end,
            &default_dimensions(),
            &default_metrics(),
        );
        assert_eq!(
            q,
            "SELECT segments.date, metrics.cost_micros, metrics.clicks, \
             metrics.impressions, metrics.conversions FROM campaign \
             WHERE segments.date BETWEEN '2026-11-13' AND '2026-11-19'"
        );
        let q = build_gaql(
            start,
            end,
            &["campaign".to_string(), "device".to_string()],
            &["ctr".to_string(), "average_cpc".to_string()],
        );
        assert_eq!(
            q,
            "SELECT campaign.name, segments.device, metrics.ctr, \
             metrics.average_cpc FROM campaign \
             WHERE segments.date BETWEEN '2026-11-13' AND '2026-11-19'"
        );
        // ad_group is a cross-resource select from campaign.
        let q = build_gaql(
            start,
            end,
            &["ad_group".to_string()],
            &["clicks".to_string()],
        );
        assert!(q.contains("ad_group.name"), "q={q}");
        assert!(q.contains("FROM campaign"), "q={q}");
    }

    #[test]
    fn parse_report_rows_converts_micros_to_currency() {
        let body: Value = serde_json::from_str(REPORT_FIXTURE).unwrap();
        let metrics = vec![
            "cost".to_string(),
            "clicks".to_string(),
            "impressions".to_string(),
            "conversions".to_string(),
            "ctr".to_string(),
            "average_cpc".to_string(),
        ];
        let rows = parse_report_rows(&body, &default_dimensions(), &metrics);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].keys, vec!["2026-11-13"]);
        // costMicros 120,000,000 -> 120.0 currency units; averageCpc
        // 1,000,000 micros -> 1.0; ctr stays a ratio.
        assert_eq!(
            rows[0].values,
            vec![120.0, 120.0, 3400.0, 8.0, 0.035294, 1.0]
        );
        assert_eq!(
            rows[1].values,
            vec![40.0, 40.0, 1100.0, 2.0, 0.036364, 1.0]
        );
        assert_eq!(
            parse_report_rows(&serde_json::json!({}), &default_dimensions(), &metrics).len(),
            0
        );
    }

    #[test]
    fn parse_report_rows_reads_campaign_dimension() {
        let body: Value = serde_json::from_str(REPORT_FIXTURE).unwrap();
        let rows = parse_report_rows(
            &body,
            &["campaign".to_string()],
            &["clicks".to_string()],
        );
        assert_eq!(rows[0].keys, vec!["Brand Search"]);
        assert_eq!(rows[0].values, vec![120.0]);
        assert_eq!(rows[1].keys, vec!["Generic Search"]);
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
        assert!(validate_dimensions(&["date".to_string()]).is_ok());
        assert!(validate_dimensions(&["campaign".to_string(), "device".to_string()]).is_ok());
        assert!(validate_dimensions(&["foo".to_string()]).is_err());
        assert!(validate_dimensions(&[]).is_err());
        assert!(validate_dimensions(&[
            "date".to_string(),
            "campaign".to_string(),
            "device".to_string(),
            "ad_group".to_string(),
        ])
        .is_err());
    }

    #[test]
    fn validate_metrics_accepts_allowlist_only() {
        assert!(validate_metrics(&["cost".to_string()]).is_ok());
        assert!(validate_metrics(&default_metrics()).is_ok());
        assert!(validate_metrics(&[
            "cost".to_string(),
            "clicks".to_string(),
            "impressions".to_string(),
            "conversions".to_string(),
            "ctr".to_string(),
            "average_cpc".to_string(),
        ])
        .is_ok());
        assert!(validate_metrics(&["spend".to_string()]).is_err());
        assert!(validate_metrics(&["foo".to_string()]).is_err());
        assert!(validate_metrics(&[]).is_err());
    }

    #[test]
    fn join_compare_flags_20_percent_moves() {
        let metrics = default_metrics();
        let current: Vec<ReportRow> =
            parse_report_rows(&serde_json::from_str(REPORT_FIXTURE).unwrap(), &default_dimensions(), &metrics);
        let prev: Vec<ReportRow> =
            parse_report_rows(&serde_json::from_str(REPORT_PREV_FIXTURE).unwrap(), &default_dimensions(), &metrics);
        // Keys differ between fixtures (different dates), so join on the
        // same fixture to exercise the flag logic on matching keys.
        let joined = join_compare(current.clone(), prev.clone(), &metrics);
        // No key overlap: prev is null, not moved.
        assert_eq!(joined[0]["cost_prev"], Value::Null);
        assert_eq!(joined[0]["moved"], serde_json::json!(false));

        let joined = join_compare(current.clone(), current.clone(), &metrics);
        assert_eq!(joined[0]["cost_prev"], serde_json::json!(120.0));
        assert_eq!(joined[0]["cost_change_pct"], serde_json::json!(0.0));
        assert_eq!(joined[0]["moved"], serde_json::json!(false));

        // 100 -> 120 cost = +20% exactly -> moved; clicks decide too.
        let cur = vec![ReportRow {
            keys: vec!["2026-11-13".to_string()],
            values: vec![120.0, 120.0, 3400.0, 8.0],
        }];
        let prv = vec![ReportRow {
            keys: vec!["2026-11-13".to_string()],
            values: vec![100.0, 100.0, 3000.0, 7.0],
        }];
        let joined = join_compare(cur, prv, &metrics);
        assert_eq!(joined[0]["cost_prev"], serde_json::json!(100.0));
        assert_eq!(joined[0]["cost_change_pct"], serde_json::json!(20.0));
        assert_eq!(joined[0]["moved"], serde_json::json!(true));
        // Only conversions move, cost/clicks flat -> not moved.
        let cur = vec![ReportRow {
            keys: vec!["2026-11-13".to_string()],
            values: vec![100.0, 100.0, 3000.0, 14.0],
        }];
        let prv = vec![ReportRow {
            keys: vec!["2026-11-13".to_string()],
            values: vec![100.0, 100.0, 3000.0, 7.0],
        }];
        let joined = join_compare(cur, prv, &metrics);
        assert_eq!(joined[0]["conversions_change_pct"], serde_json::json!(100.0));
        assert_eq!(joined[0]["moved"], serde_json::json!(false));
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn tools_degrade_honestly_when_not_connected() {
        let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
        let (_dir, _home) = isolated_home();

        let err = GAdsAccounts::new()
            .execute(serde_json::json!({}))
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::Other(_)), "err={err}");
        assert!(err.to_string().contains("not connected"), "err={err}");

        let err = GAdsReport::new()
            .execute(serde_json::json!({
                "customer_id": "1234567890",
                "start_date": "2026-11-13",
                "end_date": "2026-11-19",
            }))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("not connected"), "err={err}");
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn accounts_tool_lists_from_mock() {
        let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
        let (_dir, _home) = isolated_home();
        save_test_token().await;
        let (base, handle) = mock_server(vec![(200, ACCOUNTS_FIXTURE)]).await;
        let conn = GAdsConnector::with_api_base(base);
        let accounts = conn.list_accounts().await.expect("list_accounts");
        assert_eq!(accounts.len(), 2);
        assert_eq!(accounts[0].customer_id, "1234567890");
        let reqs = handle.await.expect("mock done");
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].0, "GET");
        assert!(
            reqs[0].1.contains("/customers:listAccessibleCustomers"),
            "path={}",
            reqs[0].1
        );
        // No developer-token header is sent (sunset 2026-09-09).
        assert!(
            !reqs[0].2.to_lowercase().contains("developer-token"),
            "headers={}",
            reqs[0].2
        );
        assert!(
            !reqs[0].3.contains("ya29.test"),
            "token must not be in the request body"
        );
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn report_tool_posts_search_and_compares() {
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
        let tool = GAdsReport {
            conn: GAdsConnector::with_api_base(base),
        };
        let out = tool
            .execute(serde_json::json!({
                "customer_id": "123-456-7890",
                "start_date": "2026-11-13",
                "end_date": "2026-11-14",
                "compare": true,
            }))
            .await
            .expect("report tool with compare");
        let rows = out["rows"].as_array().expect("rows array");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["keys"], serde_json::json!(["2026-11-13"]));
        assert_eq!(rows[0]["cost"], serde_json::json!(120.0));
        assert_eq!(rows[0]["clicks"], serde_json::json!(120.0));
        assert_eq!(rows[0]["cost_prev"], Value::Null);
        assert_eq!(rows[0]["moved"], serde_json::json!(false));
        assert_eq!(out["totals"]["cost"], serde_json::json!(160.0));
        assert_eq!(out["totals"]["clicks"], serde_json::json!(160.0));
        assert_eq!(out["compared_with"]["start_date"], serde_json::json!("2026-11-11"));
        assert_eq!(out["compared_with"]["end_date"], serde_json::json!("2026-11-12"));
        assert_eq!(
            out["compared_with"]["totals"]["cost"],
            serde_json::json!(160.0)
        );
        let reqs = handle.await.expect("mock done");
        assert_eq!(reqs.len(), 2);
        for (method, path, headers, body) in &reqs {
            assert_eq!(method, "POST");
            assert!(
                path.contains("/customers/1234567890/googleAds:search"),
                "path={path}"
            );
            // No developer-token header is sent (sunset 2026-09-09).
            assert!(
                !headers.to_lowercase().contains("developer-token"),
                "headers={headers}"
            );
            let parsed: Value = serde_json::from_str(body).expect("request body is JSON");
            // The field list is the same for both periods; the date range
            // differs (checked separately below).
            assert!(
                parsed["query"]
                    .as_str()
                    .unwrap()
                    .starts_with(
                        "SELECT segments.date, metrics.cost_micros, metrics.clicks, \
                         metrics.impressions, metrics.conversions FROM campaign \
                         WHERE segments.date BETWEEN"
                    ),
                "query={}",
                parsed["query"]
            );
            assert_eq!(parsed["pageSize"], serde_json::json!("25"));
        }
        // Current period first, previous period second.
        let first: Value = serde_json::from_str(&reqs[0].3).unwrap();
        assert!(first["query"]
            .as_str()
            .unwrap()
            .contains("BETWEEN '2026-11-13' AND '2026-11-14'"));
        let second: Value = serde_json::from_str(&reqs[1].3).unwrap();
        assert!(second["query"]
            .as_str()
            .unwrap()
            .contains("BETWEEN '2026-11-11' AND '2026-11-12'"));
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn report_tool_sends_login_customer_id_header() {
        let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
        let (_dir, _home) = isolated_home();
        save_test_token().await;
        let (base, handle) = mock_server(vec![(200, REPORT_FIXTURE)]).await;
        let tool = GAdsReport {
            conn: GAdsConnector::with_api_base(base),
        };
        let out = tool
            .execute(serde_json::json!({
                "customer_id": "1234567890",
                "start_date": "2026-11-13",
                "end_date": "2026-11-14",
                "login_customer_id": "1112223334",
            }))
            .await
            .expect("report tool with login_customer_id");
        assert_eq!(out["rows"].as_array().unwrap().len(), 2);
        let reqs = handle.await.expect("mock done");
        assert_eq!(reqs.len(), 1);
        assert!(
            reqs[0].2.contains("login-customer-id: 1112223334"),
            "headers={}",
            reqs[0].2
        );
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn report_tool_rejects_bad_dates_dimensions_and_metrics() {
        let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
        let (_dir, _home) = isolated_home();
        save_test_token().await;
        // Bad date format — no HTTP call is made.
        let err = GAdsReport::new()
            .execute(serde_json::json!({
                "customer_id": "1234567890",
                "start_date": "13-11-2026",
                "end_date": "2026-11-19",
            }))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("YYYY-MM-DD"), "err={err}");
        // Start after end.
        let err = GAdsReport::new()
            .execute(serde_json::json!({
                "customer_id": "1234567890",
                "start_date": "2026-11-19",
                "end_date": "2026-11-13",
            }))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("after end_date"), "err={err}");
        // Bad customer id.
        let err = GAdsReport::new()
            .execute(serde_json::json!({
                "customer_id": "not-a-number",
                "start_date": "2026-11-13",
                "end_date": "2026-11-19",
            }))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("invalid customer id"), "err={err}");
        // Bad login customer id.
        let err = GAdsReport::new()
            .execute(serde_json::json!({
                "customer_id": "1234567890",
                "start_date": "2026-11-13",
                "end_date": "2026-11-19",
                "login_customer_id": "abc",
            }))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("invalid customer id"), "err={err}");
        // Unknown dimension.
        let err = GAdsReport::new()
            .execute(serde_json::json!({
                "customer_id": "1234567890",
                "start_date": "2026-11-13",
                "end_date": "2026-11-19",
                "dimensions": ["keyword"],
            }))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("unsupported dimension"), "err={err}");
        // Unknown metric.
        let err = GAdsReport::new()
            .execute(serde_json::json!({
                "customer_id": "1234567890",
                "start_date": "2026-11-13",
                "end_date": "2026-11-19",
                "metrics": ["spend"],
            }))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("unsupported metric"), "err={err}");
    }
}
