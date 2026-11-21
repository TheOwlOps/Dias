//! QuickBooks Online connector — read-only company info, reports, and
//! SELECT-only queries.
//!
//! Wraps the QuickBooks Online Accounting API v3
//! (`quickbooks.api.intuit.com`, sandbox
//! `sandbox-quickbooks.api.intuit.com`). Auth is Intuit OAuth 2.0
//! (authorization-code flow), the same shape as the other OAuth
//! connectors: the user opens the URL from [`Connector::connect_url`],
//! authorizes the app in the browser, then the code comes back to Boom
//! (`exchange_code` / the one-click callback).
//!
//! The token lives in `$BOOM_HOME/connectors/qbooks.json` (mode 0600),
//! written atomically by the `super::` token helpers. Tokens are never
//! logged. The OAuth client is the user's own Intuit app
//! (`BOOM_INTUIT_CLIENT_ID` / `BOOM_INTUIT_CLIENT_SECRET` env vars, or
//! the UI-saved config) — Intuit issues separate Development (sandbox)
//! and Production key pairs in the developer portal, so the environment
//! (`BOOM_INTUIT_ENVIRONMENT`, `sandbox` or `production`, default
//! `production`) is stored with the token at exchange time and selects
//! the API base for every later call.
//!
//! OAuth scope (Intuit publishes no read-only scope for the Accounting
//! API — the scope list is exactly `com.intuit.quickbooks.accounting`,
//! `com.intuit.quickbooks.payment`, and the OpenID scopes):
//!   * `com.intuit.quickbooks.accounting`
//!
//! Read-only is therefore enforced by this connector, not by the scope:
//! the only API calls in this file are `GET companyinfo`, `GET
//! reports/{ProfitAndLoss|CashFlow|AgedReceivables}`, and `GET query`
//! with a `SELECT` built from validated parts. No create / update /
//! delete endpoint is called anywhere here, so the connector can never
//! draft an invoice, record a payment, or change the books — even though
//! the token technically carries the full accounting scope. (Grok Bot's
//! announced QuickBooks capability also drafts invoices and reminders
//! for the owner to approve; that is a write and is deliberately OUT of
//! this connector — see the follow-up note in the report tool docs.)
//!
//! Every API call is scoped to one company by its `realmId`, which
//! Intuit returns in the OAuth redirect (`?code=…&realmId=…`). The
//! one-click callback captures it (see
//! [`Connector::exchange_code_with_callback`]); the manual paste flow
//! takes the code plus the realm id (`"<code> <realmId>"`, or the whole
//! callback URL). Without a realm id the connector refuses to exchange
//! — there is no API to discover the company id.
//!
//! API facts (Intuit developer docs, read 2026-11-21):
//!   * OAuth: authorize `https://appcenter.intuit.com/connect/oauth2`,
//!     token `https://oauth.platform.intuit.com/oauth2/v1/tokens/bearer`
//!     (Basic auth `base64(client_id:client_secret)`, form-encoded
//!     `grant_type=authorization_code` / `refresh_token`).
//!     Access tokens live 3600s; refresh tokens rotate on use, rolling
//!     100-day expiry, 5-year hard maximum — always store the fresh
//!     refresh token when the response carries one.
//!   * Accounting API v3, minor version 75 (versions 1–74 retired
//!     2025-08-01; requests without `minorversion` are served as 75).
//!   * Query: `GET /v3/company/{realmId}/query?query=SELECT …` — the
//!     query language is SELECT-only by construction; at most 1000
//!     entities per query (this connector caps at 100 per call).
//!   * Reports: `GET /v3/company/{realmId}/reports/{ReportName}`.
//!     ProfitAndLoss / CashFlow take `start_date` / `end_date` (+
//!     `accounting_method=Accrual|Cash`); AgedReceivables is an as-of
//!     report — it takes `report_date` and ignores a date range.
//!     Responses are a Header / Columns / Rows tree of Section / Data
//!     rows with Summary `ColData`; aging buckets are Current, 1–30,
//!     31–60, 61–90, 91 and over.
//!   * Throttling (per realm): 500 requests/min, 10 concurrent
//!     requests/sec per realm+app, 40 batch requests/min; 429 on
//!     exceed (Intuit: wait 60s before retrying).
//!
//! Tools:
//!   * `qbooks_company` — the connected company's info (name, legal
//!     name, country, address, fiscal-year start month).
//!   * `qbooks_report` — ProfitAndLoss / CashFlow / AgedReceivables
//!     for a date range; with `compare: true` it also pulls the
//!     previous equal-length period (as-of the previous period end for
//!     AgedReceivables) and flags the report when any final-summary
//!     value moved by >= 20% (the "Monday Website Check" shape).
//!   * `qbooks_query` — read-only SELECT over Invoice, Customer, Bill
//!     and Vendor, built from validated parts (never free-form SQL):
//!     unpaid invoices are `entity=Invoice, where="Balance > '0'"`.
//!
//! Security contract (same as every connector in `super`): tokens NEVER
//! appear in logs, error messages, or `Debug` output; every HTTP call has
//! a timeout; `exchange_code` persists the token itself via `save_token`.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use base64::Engine as _;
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
const CONNECTOR_ID: &str = "qbooks";

const OAUTH_AUTH_URL: &str = "https://appcenter.intuit.com/connect/oauth2";
const OAUTH_TOKEN_URL: &str = "https://oauth.platform.intuit.com/oauth2/v1/tokens/bearer";

/// Production Accounting API base (no `/v3` — appended per call).
const API_BASE_PRODUCTION: &str = "https://quickbooks.api.intuit.com";
/// Sandbox Accounting API base. Sandbox companies only work here;
/// production companies only work on the production base (Intuit
/// answers the wrong base with a 400, not a redirect).
const API_BASE_SANDBOX: &str = "https://sandbox-quickbooks.api.intuit.com";

/// Current minor version (1–74 retired 2025-08-01; requests without a
/// `minorversion` are served as 75, but always send it explicitly).
const MINOR_VERSION: u32 = 75;

/// Documented redirect URI. The code is pasted manually into `exchange_code`
/// until a local callback server exists.
const REDIRECT_URI: &str = "http://localhost:18080/api/connectors/qbooks/callback";

/// The single OAuth scope this connector requests. Intuit publishes no
/// read-only accounting scope; read-only is enforced by only ever
/// calling the GET endpoints (see the module docs).
const SCOPES: &str = "com.intuit.quickbooks.accounting";

/// Every HTTP call (OAuth + QuickBooks API) gets this deadline.
const HTTP_TIMEOUT: Duration = Duration::from_secs(30);

/// Refresh a bit early so a call started just before expiry still succeeds.
const EXPIRY_SKEW_SECS: i64 = 60;

/// Honest-degrade message returned by every tool while not connected.
pub const NOT_CONNECTED_MSG: &str =
    "quickbooks is not connected — open Settings → Connectors to connect";

/// Reports the report tool accepts. ProfitAndLoss / CashFlow are period
/// reports (`start_date`/`end_date`); AgedReceivables is an as-of report
/// (`report_date`, the period end).
const ALLOWED_REPORTS: [&str; 3] = ["ProfitAndLoss", "CashFlow", "AgedReceivables"];

/// Entities the query tool accepts — the ones behind "who owes you" and
/// "what do you owe". Everything else is rejected before any HTTP call.
const ALLOWED_ENTITIES: [&str; 4] = ["Invoice", "Customer", "Bill", "Vendor"];

/// Default / maximum rows a single tool call returns (the API pages beyond
/// this; the cap keeps one call from flooding the turn context).
const DEFAULT_ROW_LIMIT: u64 = 25;
const MAX_ROW_LIMIT: u64 = 100;

/// A report whose final-summary value moved by at least this much versus
/// the previous period is flagged `moved: true` in compare mode.
const MOVE_THRESHOLD_PCT: f64 = 20.0;

/// Words / tokens that must never appear in a caller-supplied WHERE or
/// ORDER BY clause. The query language is SELECT-only; anything else is
/// rejected before it is built into a query string.
const FORBIDDEN_CLAUSE_WORDS: [&str; 10] = [
    "insert", "update", "delete", "create", "drop", "alter", "truncate", "union", "into",
    "select",
];
const FORBIDDEN_CLAUSE_TOKENS: [&str; 4] = [";", "--", "/*", "*/"];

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

/// The company (realm) id stored with the token at exchange time.
fn realm_id(tok: &ConnectorToken) -> Option<String> {
    tok.extra
        .get("realm_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// `sandbox` or `production` for this token: stored at exchange time,
/// else the `BOOM_INTUIT_ENVIRONMENT` env var, else production.
fn environment(tok: &ConnectorToken) -> Result<String, ToolError> {
    let env = tok
        .extra
        .get("environment")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| std::env::var("BOOM_INTUIT_ENVIRONMENT").ok())
        .unwrap_or_else(|| "production".to_string());
    let env = env.trim().to_ascii_lowercase();
    match env.as_str() {
        "sandbox" | "production" => Ok(env),
        other => Err(ToolError::Other(format!(
            "invalid QuickBooks environment '{other}' — use sandbox or production \
             (BOOM_INTUIT_ENVIRONMENT); disconnect and reconnect to change it"
        ))),
    }
}

/// Environment in force when no token exists yet (exchange time):
/// `BOOM_INTUIT_ENVIRONMENT`, else production.
fn exchange_environment() -> Result<String, ToolError> {
    let env = std::env::var("BOOM_INTUIT_ENVIRONMENT")
        .ok()
        .unwrap_or_else(|| "production".to_string());
    let env = env.trim().to_ascii_lowercase();
    match env.as_str() {
        "sandbox" | "production" => Ok(env),
        other => Err(ToolError::Other(format!(
            "invalid QuickBooks environment '{other}' — use sandbox or production \
             (BOOM_INTUIT_ENVIRONMENT)"
        ))),
    }
}

/// OAuth client id: env first, then the UI-saved config file, then the
/// `extra.client_id` saved in the token file from a previous exchange (lets
/// `connect_url` keep working after the env var is removed).
fn client_id() -> Option<String> {
    if let Ok(v) = std::env::var("BOOM_INTUIT_CLIENT_ID") {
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

/// OAuth client secret: env first, then the UI-saved config file.
/// Intuit clients are confidential — unlike Google desktop clients there
/// is no public-client form, so a missing secret is a hard error, never
/// silently omitted.
fn client_secret() -> Option<String> {
    if let Ok(v) = std::env::var("BOOM_INTUIT_CLIENT_SECRET") {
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
    // No `state` here: the one-click flow appends the server-minted
    // single-use state in `oauth_authorize_url` (a second `state`
    // param would make Intuit return the wrong one).
    format!(
        "{OAUTH_AUTH_URL}?client_id={}&redirect_uri={}&response_type=code&scope={}",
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
    format!("QuickBooks OAuth failed: {desc}")
}

/// Intuit API fault shape: `{"Fault": {"Error": [{"Message": "…",
/// "code": "…"}], "type": "…"}}`. Anything else degrades to the HTTP
/// status.
fn api_error(body: &Value, status: u16) -> String {
    let msg = body
        .get("Fault")
        .and_then(|f| f.get("Error"))
        .and_then(Value::as_array)
        .and_then(|e| e.first())
        .and_then(|e| e.get("Message"))
        .and_then(Value::as_str);
    match msg {
        Some(m) => format!("QuickBooks API error (HTTP {status}): {m}"),
        None => format!("QuickBooks API error (HTTP {status})"),
    }
}

/// Basic auth header value for the token endpoint:
/// `Basic base64(client_id:client_secret)`.
fn basic_auth(client_id: &str, client_secret: &str) -> String {
    let raw = format!("{client_id}:{client_secret}");
    format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(raw.as_bytes())
    )
}

/// Validate a realm (company) id: Intuit realm ids are digits.
pub fn validate_realm_id(raw: &str) -> Result<String, ToolError> {
    let trimmed = raw.trim();
    if !trimmed.is_empty()
        && trimmed.len() <= 19
        && trimmed.chars().all(|c| c.is_ascii_digit())
    {
        Ok(trimmed.to_string())
    } else {
        Err(ToolError::InvalidArgs(format!(
            "invalid QuickBooks company id '{raw}' — the realmId is the digits \
             Intuit returns in the OAuth redirect (e.g. '123145789012345')"
        )))
    }
}

// ---------------------------------------------------------------------------
// Pure parsing / date / query helpers (unit-testable without network)
// ---------------------------------------------------------------------------

/// The connected QuickBooks company, from `GET companyinfo/{realmId}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompanyInfo {
    pub company_id: String,
    pub company_name: String,
    pub legal_name: String,
    pub country: String,
    pub email: String,
    pub fiscal_year_start_month: String,
    pub address: String,
    pub website: String,
}

fn str_field<'a>(obj: &'a Value, key: &str) -> &'a str {
    obj.get(key).and_then(Value::as_str).unwrap_or("")
}

/// Parse the `CompanyInfo` object of a companyinfo response. Unknown /
/// missing fields degrade to empty strings rather than failing the call.
pub fn parse_company_info(body: &Value) -> Option<CompanyInfo> {
    let info = body.get("CompanyInfo")?;
    let addr = info.get("CompanyAddr");
    let mut parts: Vec<&str> = Vec::new();
    if let Some(a) = addr {
        for key in ["Line1", "Line2", "Line3", "City", "CountrySubDivisionCode", "PostalCode"] {
            let v = str_field(a, key);
            if !v.is_empty() {
                parts.push(v);
            }
        }
    }
    let country = str_field(info, "Country");
    Some(CompanyInfo {
        company_id: str_field(info, "Id").to_string(),
        company_name: str_field(info, "CompanyName").to_string(),
        legal_name: str_field(info, "LegalName").to_string(),
        country: country.to_string(),
        email: info
            .get("Email")
            .map(|e| str_field(e, "Address"))
            .unwrap_or("")
            .to_string(),
        fiscal_year_start_month: str_field(info, "FiscalYearStartMonth").to_string(),
        address: parts.join(", "),
        website: info
            .get("WebAddr")
            .map(|w| str_field(w, "URI"))
            .unwrap_or("")
            .to_string(),
    })
}

/// Read a JSON number that may arrive as a string ("123", "45.6",
/// "1,234.56") or a native number; unparsable values degrade to `None`
/// rather than failing the whole report.
pub fn as_money(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => {
            let cleaned: String = s.chars().filter(|c| *c != ',' && !c.is_whitespace()).collect();
            if cleaned.is_empty() {
                None
            } else {
                cleaned.parse::<f64>().ok()
            }
        }
        _ => None,
    }
}

/// One flat row of a report response. `values` are aligned with
/// `columns[1..]` (the first column is the label); `None` where the cell
/// is not a number (e.g. a blank total).
#[derive(Debug, Clone, PartialEq)]
pub struct ReportRow {
    pub depth: usize,
    pub kind: String,
    pub label: String,
    pub values: Vec<Option<f64>>,
}

fn row_from_coldata(depth: usize, kind: &str, coldata: &[Value]) -> ReportRow {
    let label = coldata
        .first()
        .and_then(|v| v.get("value"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    // Each cell is `{"value": "123.45"}` — unwrap to the inner value
    // before parsing it as money.
    let values = coldata[1..]
        .iter()
        .map(|c| c.get("value").and_then(as_money))
        .collect();
    ReportRow {
        depth,
        kind: kind.to_string(),
        label,
        values,
    }
}

fn walk_report_rows(rows: &Value, depth: usize, out: &mut Vec<ReportRow>) {
    let Some(arr) = rows.get("Row").and_then(Value::as_array) else {
        return;
    };
    for r in arr {
        let row_type = r.get("type").and_then(Value::as_str).unwrap_or("");
        match row_type {
            "Data" => {
                if let Some(cd) = r.get("ColData").and_then(Value::as_array) {
                    out.push(row_from_coldata(depth, "data", cd));
                }
            }
            "Section" => {
                if let Some(h) = r
                    .get("Header")
                    .and_then(|h| h.get("ColData"))
                    .and_then(Value::as_array)
                {
                    out.push(row_from_coldata(depth, "section", h));
                }
                if let Some(inner) = r.get("Rows") {
                    walk_report_rows(inner, depth + 1, out);
                }
                if let Some(s) = r
                    .get("Summary")
                    .and_then(|s| s.get("ColData"))
                    .and_then(Value::as_array)
                {
                    out.push(row_from_coldata(depth, "summary", s));
                }
            }
            // Unknown row shape: recurse into nested rows if any, so a
            // future report shape degrades to fewer rows, not an error.
            _ => {
                if let Some(inner) = r.get("Rows") {
                    walk_report_rows(inner, depth + 1, out);
                }
            }
        }
    }
}

/// A parsed report: column titles, flat rows in document order, and the
/// values of the last summary row (the report's grand total — e.g. Net
/// Income for ProfitAndLoss, the bucket totals for AgedReceivables).
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedReport {
    pub columns: Vec<String>,
    pub rows: Vec<ReportRow>,
    pub summary_label: String,
    pub summary_values: Vec<Option<f64>>,
}

pub fn parse_report(body: &Value) -> ParsedReport {
    let columns: Vec<String> = body
        .get("Columns")
        .and_then(|c| c.get("Column"))
        .and_then(Value::as_array)
        .map(|cols| {
            cols.iter()
                .map(|c| {
                    c.get("ColTitle")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string()
                })
                .collect()
        })
        .unwrap_or_default();
    let mut rows: Vec<ReportRow> = Vec::new();
    if let Some(top) = body.get("Rows") {
        walk_report_rows(top, 0, &mut rows);
        // A top-level Summary (AgedReceivables carries one) is the
        // report's grand total — keep it as the final summary row.
        if let Some(s) = top
            .get("Summary")
            .and_then(|s| s.get("ColData"))
            .and_then(Value::as_array)
        {
            rows.push(row_from_coldata(0, "summary", s));
        }
    }
    let (summary_label, summary_values) = rows
        .iter()
        .rev()
        .find(|r| r.kind == "summary")
        .map(|r| (r.label.clone(), r.values.clone()))
        .unwrap_or_default();
    ParsedReport {
        columns,
        rows,
        summary_label,
        summary_values,
    }
}

/// Percentage change from `prev` to `current`. `None` when either side is
/// missing or the previous value is zero (a change from nothing is not a
/// percentage).
pub fn pct_change(current: Option<f64>, prev: Option<f64>) -> Option<f64> {
    let (c, p) = (current?, prev?);
    if p == 0.0 {
        return None;
    }
    Some((c - p) / p * 100.0)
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

/// Validate the requested report against the allowlist.
pub fn validate_report(report: &str) -> Result<String, ToolError> {
    if ALLOWED_REPORTS.contains(&report) {
        Ok(report.to_string())
    } else {
        Err(ToolError::InvalidArgs(format!(
            "unsupported report '{report}' — use one of: {}",
            ALLOWED_REPORTS.join(", ")
        )))
    }
}

/// Validate the accounting method (`Accrual` or `Cash`). Only applies to
/// ProfitAndLoss / CashFlow; AgedReceivables ignores it.
pub fn validate_accounting_method(method: &str) -> Result<String, ToolError> {
    match method {
        "Accrual" | "Cash" => Ok(method.to_string()),
        other => Err(ToolError::InvalidArgs(format!(
            "unsupported accounting_method '{other}' — use Accrual or Cash"
        ))),
    }
}

/// Validate the requested entity against the allowlist.
pub fn validate_entity(entity: &str) -> Result<String, ToolError> {
    if ALLOWED_ENTITIES.contains(&entity) {
        Ok(entity.to_string())
    } else {
        Err(ToolError::InvalidArgs(format!(
            "unsupported entity '{entity}' — query only reads one of: {}",
            ALLOWED_ENTITIES.join(", ")
        )))
    }
}

/// One field of a SELECT: `*` or a bare `FieldName` (letters, digits,
/// underscore, starting with a letter or underscore). Anything else —
/// functions, dots, quotes — is rejected.
fn valid_field(field: &str) -> bool {
    let f = field.trim();
    if f == "*" {
        return true;
    }
    !f.is_empty()
        && f.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !f.chars().next().unwrap().is_ascii_digit()
}

/// Validate caller-supplied WHERE / ORDER BY text: no forbidden word
/// (whole-word match, case-insensitive) and no statement terminator or
/// comment token. The query language is SELECT-only by construction.
pub fn validate_clause(clause: &str, what: &str) -> Result<(), ToolError> {
    for token in FORBIDDEN_CLAUSE_TOKENS {
        if clause.contains(token) {
            return Err(ToolError::InvalidArgs(format!(
                "forbidden token '{token}' in {what} — the query tool is read-only SELECT"
            )));
        }
    }
    let lowered = clause.to_ascii_lowercase();
    let words: Vec<&str> = lowered
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|w| !w.is_empty())
        .collect();
    for forbidden in FORBIDDEN_CLAUSE_WORDS {
        if words.contains(&forbidden) {
            return Err(ToolError::InvalidArgs(format!(
                "forbidden word '{forbidden}' in {what} — the query tool is read-only SELECT"
            )));
        }
    }
    Ok(())
}

/// Build the SELECT statement for the query endpoint from validated
/// parts. `fields` empty means `*`. The statement is always a single
/// SELECT with an explicit `STARTPOSITION` / `MAXRESULTS` window.
pub fn build_query(
    entity: &str,
    fields: &[String],
    where_clause: Option<&str>,
    order_by: Option<&str>,
    start_position: u64,
    max_results: u64,
) -> String {
    let field_list = if fields.is_empty() {
        "*".to_string()
    } else {
        fields.join(", ")
    };
    let mut q = format!("SELECT {field_list} FROM {entity}");
    if let Some(w) = where_clause.filter(|w| !w.trim().is_empty()) {
        q.push_str(&format!(" WHERE {}", w.trim()));
    }
    if let Some(o) = order_by.filter(|o| !o.trim().is_empty()) {
        q.push_str(&format!(" ORDERBY {}", o.trim()));
    }
    q.push_str(&format!(
        " STARTPOSITION {start_position} MAXRESULTS {max_results}"
    ));
    q
}

/// Validate an ORDER BY clause: `Field [ASC|DESC]`, field a bare
/// identifier (see [`valid_field`]).
pub fn validate_order_by(order_by: &str) -> Result<(), ToolError> {
    let parts: Vec<&str> = order_by.split_whitespace().collect();
    if parts.len() > 2 || parts.is_empty() {
        return Err(ToolError::InvalidArgs(format!(
            "invalid order_by '{order_by}' — use 'Field' or 'Field ASC|DESC'"
        )));
    }
    if !valid_field(parts[0]) {
        return Err(ToolError::InvalidArgs(format!(
            "invalid order_by field '{}'",
            parts[0]
        )));
    }
    if parts.len() == 2 {
        let dir = parts[1].to_ascii_uppercase();
        if dir != "ASC" && dir != "DESC" {
            return Err(ToolError::InvalidArgs(format!(
                "invalid order_by direction '{}' — use ASC or DESC",
                parts[1]
            )));
        }
    }
    validate_clause(order_by, "order_by")
}

/// Parse a query response: the entity rows plus the total count when the
/// API reports one. Unknown/missing shapes degrade to an empty list.
pub fn parse_query_rows(body: &Value, entity: &str) -> (Vec<Value>, Option<u64>) {
    let Some(qr) = body.get("QueryResponse") else {
        return (Vec::new(), None);
    };
    let rows = qr
        .get(entity)
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let total = qr
        .get("totalCount")
        .and_then(|t| match t {
            Value::Number(n) => n.as_u64(),
            Value::String(s) => s.parse::<u64>().ok(),
            _ => None,
        });
    (rows, total)
}

/// Split what the user pasted for the manual exchange flow into
/// `(code, realm_id)`:
/// * a full callback URL (`…/callback?code=…&realmId=…`) — both values
///   are read out of the query string (percent-decoded);
/// * `"<code> <realmId>"` — two whitespace-separated tokens;
/// * a bare code — realm id missing (the caller then gets a clear error).
pub fn parse_pasted_code(input: &str) -> (String, Option<String>) {
    let trimmed = input.trim();
    if trimmed.contains("code=") {
        let query = trimmed.split('?').nth(1).unwrap_or(trimmed);
        let mut code = String::new();
        let mut realm: Option<String> = None;
        for pair in query.split('&') {
            let (k, v) = match pair.split_once('=') {
                Some((k, v)) => (k, v),
                None => continue,
            };
            let decoded = percent_decode(v);
            match k {
                "code" => code = decoded,
                "realmId" => realm = Some(decoded),
                _ => {}
            }
        }
        return (code, realm);
    }
    let mut parts = trimmed.split_whitespace();
    let code = parts.next().unwrap_or("").to_string();
    let realm = parts.next().map(str::to_string);
    (code, realm)
}

/// Minimal percent-decoding for pasted callback URLs (`%XX` + `+`).
fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
                if let Ok(b) = u8::from_str_radix(hex, 16) {
                    out.push(b);
                    i += 3;
                    continue;
                }
                out.push(bytes[i]);
                i += 1;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

// ---------------------------------------------------------------------------
// Connector
// ---------------------------------------------------------------------------

/// QuickBooks Online connector. Holds no secret: the token (and the
/// realm id + environment in its `extra`) is reloaded from the token
/// file on every call, so `exchange_code`/`disconnect` take effect
/// immediately. The API base is injectable so tests can drive a local
/// mock server.
#[derive(Clone)]
pub struct QBooksConnector {
    api_base_override: Option<String>,
    /// Test override for the OAuth token endpoint (same pattern as the
    /// API base: lets tests drive the token exchange / refresh against
    /// a local mock instead of `oauth.platform.intuit.com`).
    token_url_override: Option<String>,
}

impl QBooksConnector {
    /// Production constructor: real QuickBooks API, token from `$BOOM_HOME`.
    pub fn new() -> Self {
        Self {
            api_base_override: None,
            token_url_override: None,
        }
    }

    /// Constructor with an explicit API base — tests drive a local mock
    /// server through this.
    pub fn with_api_base(api_base: impl Into<String>) -> Self {
        Self {
            api_base_override: Some(api_base.into().trim_end_matches('/').to_string()),
            token_url_override: None,
        }
    }

    /// Constructor with an explicit OAuth token endpoint — tests drive
    /// the token exchange / refresh against a local mock through this.
    pub fn with_token_url(mut self, token_url: impl Into<String>) -> Self {
        self.token_url_override = Some(token_url.into());
        self
    }

    fn token_url(&self) -> String {
        self.token_url_override
            .clone()
            .unwrap_or_else(|| OAUTH_TOKEN_URL.to_string())
    }

    /// API base for this token: the test override, else sandbox or
    /// production from the token's stored environment.
    fn api_base(&self, tok: &ConnectorToken) -> Result<String, ToolError> {
        if let Some(base) = &self.api_base_override {
            return Ok(base.clone());
        }
        Ok(match environment(tok)?.as_str() {
            "sandbox" => API_BASE_SANDBOX.to_string(),
            _ => API_BASE_PRODUCTION.to_string(),
        })
    }

    /// The stored token plus its company id, or a clear "not connected"
    /// error. Every tool call goes through here so a token without a
    /// realm id (e.g. hand-written) fails honestly instead of building a
    /// broken URL.
    fn token_and_realm(&self) -> Result<(ConnectorToken, String), ToolError> {
        let tok = load_token(CONNECTOR_ID)
            .ok_or_else(|| ToolError::Other(NOT_CONNECTED_MSG.to_string()))?;
        let realm = realm_id(&tok).ok_or_else(|| {
            ToolError::Other(
                "quickbooks is connected without a company id — disconnect and \
                 reconnect via Settings → Connectors so Boom can store the realmId"
                    .to_string(),
            )
        })?;
        Ok((tok, realm))
    }

    /// Valid access token, refreshing via the refresh token when expired.
    async fn access_token(&self) -> Result<String, ToolError> {
        let (tok, _) = self.token_and_realm()?;
        if token_expired(&tok) {
            return self.refresh(&tok).await;
        }
        Ok(tok.access_token.clone())
    }

    /// Exchange the stored refresh token for a new access token, persist it,
    /// and return the fresh access token. Intuit rotates refresh tokens on
    /// every use — the fresh one is stored whenever the response carries
    /// it, the old one only as a fallback.
    async fn refresh(&self, tok: &ConnectorToken) -> Result<String, ToolError> {
        let refresh_token = tok.refresh_token.clone().ok_or_else(|| {
            ToolError::Other(
                "quickbooks access token expired and no refresh token is stored — reconnect via Settings → Connectors".to_string(),
            )
        })?;
        let cid = client_id().ok_or_else(|| {
            ToolError::Other(
                "Intuit OAuth client id is missing (set BOOM_INTUIT_CLIENT_ID)".to_string(),
            )
        })?;
        let secret = client_secret().ok_or_else(|| {
            ToolError::Other(
                "Intuit OAuth client secret is missing (set BOOM_INTUIT_CLIENT_SECRET)".to_string(),
            )
        })?;

        let body = format!(
            "grant_type=refresh_token&refresh_token={}",
            urlencode(&refresh_token),
        );
        let resp = http_client(HTTP_TIMEOUT)
            .post(self.token_url())
            .header("content-type", "application/x-www-form-urlencoded")
            .header("authorization", basic_auth(&cid, &secret))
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
            ToolError::Other(format!("failed saving refreshed quickbooks token: {e}"))
        })?;
        Ok(access)
    }

    /// GET a QuickBooks API URL, retrying once with a forced refresh on 401.
    async fn api_get(&self, url: &str) -> Result<Value, ToolError> {
        let token = self.access_token().await?;
        match self.get_with(&token, url).await {
            Err(ToolError::Http(ref e)) if e.contains("401") => {
                let (tok, _) = self.token_and_realm()?;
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
            .header("accept", "application/json")
            .send()
            .await
            .map_err(|e| ToolError::Http(format!("quickbooks request failed: {e}")))?;
        let status = resp.status();
        let json: Value = resp.json().await.map_err(|e| {
            ToolError::Http(format!("quickbooks: bad JSON response: {e}"))
        })?;
        if status == reqwest::StatusCode::UNAUTHORIZED {
            return Err(ToolError::Http(
                "401 Unauthorized from QuickBooks API".into(),
            ));
        }
        if !status.is_success() {
            return Err(ToolError::Http(api_error(&json, status.as_u16())));
        }
        Ok(json)
    }

    /// The connected company, from `GET companyinfo/{realmId}`.
    pub async fn get_company_info(&self) -> Result<CompanyInfo, ToolError> {
        let (tok, realm) = self.token_and_realm()?;
        let base = self.api_base(&tok)?;
        let url = format!(
            "{base}/v3/company/{realm}/companyinfo/{realm}?minorversion={MINOR_VERSION}"
        );
        let body = self.api_get(&url).await?;
        parse_company_info(&body).ok_or_else(|| {
            ToolError::Http("companyinfo response has no CompanyInfo object".into())
        })
    }

    /// Run one report. Period reports (`ProfitAndLoss`, `CashFlow`) take
    /// the date range; `AgedReceivables` is as-of and takes the period
    /// end as its `report_date` (Intuit ignores a date range for it).
    pub async fn run_report(
        &self,
        report: &str,
        start: NaiveDate,
        end: NaiveDate,
        accounting_method: &str,
    ) -> Result<ParsedReport, ToolError> {
        let (tok, realm) = self.token_and_realm()?;
        let base = self.api_base(&tok)?;
        let url = if report == "AgedReceivables" {
            format!(
                "{base}/v3/company/{realm}/reports/{report}?report_date={}&minorversion={MINOR_VERSION}",
                end.format("%Y-%m-%d"),
            )
        } else {
            format!(
                "{base}/v3/company/{realm}/reports/{report}?start_date={}&end_date={}&accounting_method={}&minorversion={MINOR_VERSION}",
                start.format("%Y-%m-%d"),
                end.format("%Y-%m-%d"),
                accounting_method,
            )
        };
        let body = self.api_get(&url).await?;
        Ok(parse_report(&body))
    }

    /// Run a SELECT built from validated parts (see [`build_query`]).
    pub async fn run_query(
        &self,
        entity: &str,
        fields: &[String],
        where_clause: Option<&str>,
        order_by: Option<&str>,
        start_position: u64,
        max_results: u64,
    ) -> Result<(Vec<Value>, Option<u64>), ToolError> {
        let (tok, realm) = self.token_and_realm()?;
        let base = self.api_base(&tok)?;
        let query = build_query(
            entity,
            fields,
            where_clause,
            order_by,
            start_position,
            max_results,
        );
        let url = format!(
            "{base}/v3/company/{realm}/query?query={}&minorversion={MINOR_VERSION}",
            urlencode(&query),
        );
        let body = self.api_get(&url).await?;
        Ok(parse_query_rows(&body, entity))
    }

    /// Exchange `code` for tokens and persist them, with the company id
    /// Intuit returned in the redirect. The realm id is required: every
    /// API call is scoped to it and there is no endpoint to discover it.
    async fn exchange_with(
        &mut self,
        code: &str,
        redirect_uri: &str,
        realm_id: Option<&str>,
    ) -> Result<(), String> {
        let code = code.trim();
        if code.is_empty() {
            return Err("authorization code is empty".to_string());
        }
        let realm = match realm_id.map(str::trim).filter(|s| !s.is_empty()) {
            Some(r) => validate_realm_id(r).map_err(|e| e.to_string())?,
            None => {
                return Err(
                    "QuickBooks did not return a company id (realmId) — reconnect \
                     through the browser flow (Settings → Connectors), which captures \
                     it from Intuit's redirect; pasting a bare code cannot work because \
                     every QuickBooks API call needs the company id"
                        .to_string(),
                );
            }
        };
        let cid = client_id().ok_or_else(|| {
            "BOOM_INTUIT_CLIENT_ID is not set — create an OAuth 2.0 app in the Intuit Developer Portal first"
                .to_string()
        })?;
        let secret = client_secret().ok_or_else(|| {
            "BOOM_INTUIT_CLIENT_SECRET is not set — create an OAuth 2.0 app in the Intuit Developer Portal first"
                .to_string()
        })?;
        let env = exchange_environment().map_err(|e| e.to_string())?;

        let body = format!(
            "grant_type=authorization_code&code={}&redirect_uri={}",
            urlencode(code),
            urlencode(redirect_uri),
        );
        let resp = http_client(HTTP_TIMEOUT)
            .post(self.token_url())
            .header("content-type", "application/x-www-form-urlencoded")
            .header("authorization", basic_auth(&cid, &secret))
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
            .map(str::to_string)
            .ok_or_else(|| {
                "token exchange: missing refresh_token — Intuit always returns one for an authorization-code exchange"
                    .to_string()
            })?;
        let expires_at = json
            .get("expires_in")
            .and_then(Value::as_i64)
            .map(|s| now_secs() + s);

        let token = ConnectorToken {
            access_token: access,
            refresh_token: Some(refresh),
            expires_at,
            extra: serde_json::json!({
                "client_id": cid,
                "realm_id": realm,
                "environment": env,
                "obtained_at": now_secs(),
            }),
        };
        save_token(CONNECTOR_ID, &token)
            .map_err(|e| format!("failed saving quickbooks token: {e}"))?;
        Ok(())
    }
}

impl Default for QBooksConnector {
    fn default() -> Self {
        Self::new()
    }
}

/// Never print the token in logs or Debug output — the struct holds no token
/// at all, and this impl makes that a compile-time guarantee.
impl std::fmt::Debug for QBooksConnector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QBooksConnector")
            .field("api_base_override", &self.api_base_override)
            .field("token_url_override", &self.token_url_override)
            .field("connected", &self.is_connected())
            .field("access_token", &"<redacted>")
            .finish()
    }
}

#[async_trait]
impl Connector for QBooksConnector {
    fn id(&self) -> &'static str {
        CONNECTOR_ID
    }

    fn name(&self) -> &'static str {
        "QuickBooks Online"
    }

    fn description(&self) -> &'static str {
        "Read-only QuickBooks Online: company info, ProfitAndLoss / CashFlow / AgedReceivables reports, and SELECT-only queries over Invoice, Customer, Bill and Vendor (unpaid invoices are Balance > 0). Never creates, updates or deletes anything."
    }

    fn auth_kind(&self) -> &'static str {
        "oauth2"
    }

    fn is_connected(&self) -> bool {
        // Like gads: an expired-but-refreshable token still counts as
        // connected — the tools refresh it on first use.
        load_token(CONNECTOR_ID).map(|t| !t.access_token.trim().is_empty()).unwrap_or(false)
    }

    fn connect_url(&self) -> Result<String, String> {
        let cid = client_id().ok_or_else(|| {
            "Intuit OAuth client is not configured: set BOOM_INTUIT_CLIENT_ID and BOOM_INTUIT_CLIENT_SECRET \
             from an Intuit Developer Portal app with the QuickBooks Online Accounting scope, then retry"
                .to_string()
        })?;
        if client_secret().is_none() {
            return Err(
                "Intuit OAuth client secret is not configured: set BOOM_INTUIT_CLIENT_SECRET \
                 (Intuit clients are confidential — a client id alone cannot exchange a code)"
                    .to_string(),
            );
        }
        Ok(build_connect_url(&cid))
    }

    fn oauth_authorize_url(&self, redirect_uri: &str, state: &str) -> Result<String, String> {
        let cid = client_id().ok_or_else(|| {
            "Intuit OAuth client is not configured: enter your Client ID and Client Secret \
             in the connector settings first (Intuit Developer Portal → Keys & OAuth)"
                .to_string()
        })?;
        // `state` is a server-minted single-use CSRF token (see
        // `crate::server::oauth_state`); the callback verifies it before
        // exchanging the code. Intuit returns the company id as `realmId`
        // in the same redirect; the callback captures it (see
        // `exchange_code_with_callback`).
        Ok(format!(
            "{}&state={}",
            build_connect_url_with_redirect(&cid, redirect_uri),
            urlencode(state)
        ))
    }

    async fn exchange_code(&mut self, code: &str) -> Result<(), String> {
        // Manual paste flow: the user pastes the code plus the company id
        // from Intuit's redirect URL — `"<code> <realmId>"`, or the whole
        // callback URL. A bare code cannot work (see `exchange_with`).
        let (parsed_code, realm) = parse_pasted_code(code);
        self.exchange_with(&parsed_code, REDIRECT_URI, realm.as_deref())
            .await
    }

    async fn exchange_code_with_redirect(
        &mut self,
        code: &str,
        redirect_uri: &str,
    ) -> Result<(), String> {
        // No realm id arrives on this path — the one-click callback uses
        // `exchange_code_with_callback` instead. Fail honestly rather than
        // exchanging a token that can never call the API.
        self.exchange_with(code, redirect_uri, None).await
    }

    async fn exchange_code_with_callback(
        &mut self,
        code: &str,
        redirect_uri: &str,
        realm_id: Option<&str>,
    ) -> Result<(), String> {
        self.exchange_with(code, redirect_uri, realm_id).await
    }

    fn instructions(&self) -> String {
        "Open the connect_url in a browser and authorize Boom for your QuickBooks company, \
         then POST {\"code\": \"<code> <realmId>\"} to /api/connectors/qbooks/token — both values are in \
         the redirect URL Intuit sends you to (…?code=…&realmId=…). The one-click browser flow \
         (GET /api/connectors/qbooks/oauth/url) captures the company id automatically."
            .to_string()
    }

    fn disconnect(&mut self) -> Result<(), String> {
        delete_token(CONNECTOR_ID)
            .map_err(|e| format!("failed deleting quickbooks token: {e}"))?;
        Ok(())
    }

    fn register_tools(&self, reg: &mut ToolRegistry) {
        // `self.clone()` shares no secret (the token is reloaded from the
        // file on every call), so the tools stay usable even if the
        // original connector handle is dropped.
        reg.register("qbooks", QBooksCompany { conn: self.clone() });
        reg.register("qbooks", QBooksReport { conn: self.clone() });
        reg.register("qbooks", QBooksQuery { conn: self.clone() });
    }
}

// ---------------------------------------------------------------------------
// Tools
// ---------------------------------------------------------------------------

// ---------------- qbooks_company ----------------

pub struct QBooksCompany {
    pub conn: QBooksConnector,
}

impl QBooksCompany {
    pub fn new() -> Self {
        Self {
            conn: QBooksConnector::new(),
        }
    }
}

impl Default for QBooksCompany {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Tool for QBooksCompany {
    fn name(&self) -> &str {
        "qbooks_company"
    }

    fn description(&self) -> &str {
        "Show the connected QuickBooks Online company: name, legal name, country, address, fiscal-year start month. Use first to confirm which company is connected. Read-only."
    }

    fn schema(&self) -> Value {
        schema_of(&[], &[])
    }

    async fn execute(&self, _args: Value) -> Result<Value, ToolError> {
        let info = self.conn.get_company_info().await?;
        Ok(serde_json::json!({
            "companyId": info.company_id,
            "companyName": info.company_name,
            "legalName": info.legal_name,
            "country": info.country,
            "email": info.email,
            "fiscalYearStartMonth": info.fiscal_year_start_month,
            "address": info.address,
            "website": info.website,
        }))
    }
}

// ---------------- qbooks_report ----------------

pub struct QBooksReport {
    pub conn: QBooksConnector,
}

impl QBooksReport {
    pub fn new() -> Self {
        Self {
            conn: QBooksConnector::new(),
        }
    }
}

impl Default for QBooksReport {
    fn default() -> Self {
        Self::new()
    }
}

fn report_row_json(row: &ReportRow) -> Value {
    serde_json::json!({
        "depth": row.depth,
        "kind": row.kind,
        "label": row.label,
        "values": row.values,
    })
}

fn summary_json(label: &str, values: &[Option<f64>]) -> Value {
    serde_json::json!({ "label": label, "values": values })
}

#[async_trait]
impl Tool for QBooksReport {
    fn name(&self) -> &str {
        "qbooks_report"
    }

    fn description(&self) -> &str {
        "Run a QuickBooks Online report for a YYYY-MM-DD date range: ProfitAndLoss or CashFlow (period report, accounting_method Accrual or Cash, default Accrual), or AgedReceivables (as-of report — the period end is its report_date; buckets Current / 1-30 / 31-60 / 61-90 / 91 and over). Rows come back flat with depth and kind (section/data/summary); summary is the report's final total (e.g. Net Income). With compare=true it also pulls the previous equal-length period and flags the report moved=true when any final-summary value moved by 20% or more. Read-only. Drafting invoices, estimates or reminders is NOT part of this tool — those are writes."
    }

    fn schema(&self) -> Value {
        schema_of(
            &[
                ("report", "string", "Report name: ProfitAndLoss, CashFlow or AgedReceivables"),
                ("start_date", "string", "Start date, YYYY-MM-DD"),
                ("end_date", "string", "End date, YYYY-MM-DD"),
                ("accounting_method", "string", "Accrual or Cash (default Accrual; only applies to ProfitAndLoss / CashFlow)"),
                ("compare", "boolean", "Also pull the previous equal-length period and flag the report when any final-summary value moved >= 20% (default false)"),
            ],
            &["report", "start_date", "end_date"],
        )
    }

    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let report = validate_report(&req_str(&args, "report")?)?;
        let start = parse_date(&req_str(&args, "start_date")?)?;
        let end = parse_date(&req_str(&args, "end_date")?)?;
        if start > end {
            return Err(ToolError::InvalidArgs(format!(
                "start_date {start} is after end_date {end}"
            )));
        }
        let accounting_method = match args.get("accounting_method") {
            None | Some(Value::Null) => "Accrual".to_string(),
            Some(v) => validate_accounting_method(
                v.as_str().ok_or_else(|| {
                    ToolError::InvalidArgs("accounting_method must be a string".to_string())
                })?,
            )?,
        };
        let compare = opt_bool(&args, "compare", false);

        let parsed = self
            .conn
            .run_report(&report, start, end, &accounting_method)
            .await?;
        if !compare {
            return Ok(serde_json::json!({
                "report": report,
                "start_date": start.format("%Y-%m-%d").to_string(),
                "end_date": end.format("%Y-%m-%d").to_string(),
                "accounting_method": accounting_method,
                "columns": parsed.columns,
                "rows": parsed.rows.iter().map(report_row_json).collect::<Vec<_>>(),
                "summary": summary_json(&parsed.summary_label, &parsed.summary_values),
            }));
        }

        let (prev_start, prev_end) = previous_period(start, end);
        let prev = self
            .conn
            .run_report(&report, prev_start, prev_end, &accounting_method)
            .await?;
        // `moved` when any final-summary value moved >= 20%.
        let changes: Vec<Option<f64>> = parsed
            .summary_values
            .iter()
            .zip(prev.summary_values.iter())
            .map(|(c, p)| pct_change(*c, *p))
            .collect();
        let moved = changes
            .iter()
            .any(|c| c.map(|v| v.abs() >= MOVE_THRESHOLD_PCT).unwrap_or(false));
        Ok(serde_json::json!({
            "report": report,
            "start_date": start.format("%Y-%m-%d").to_string(),
            "end_date": end.format("%Y-%m-%d").to_string(),
            "accounting_method": accounting_method,
            "columns": parsed.columns,
            "rows": parsed.rows.iter().map(report_row_json).collect::<Vec<_>>(),
            "summary": summary_json(&parsed.summary_label, &parsed.summary_values),
            "summary_prev": summary_json(&prev.summary_label, &prev.summary_values),
            "summary_change_pct": changes,
            "moved": moved,
            "compared_with": {
                "start_date": prev_start.format("%Y-%m-%d").to_string(),
                "end_date": prev_end.format("%Y-%m-%d").to_string(),
            },
        }))
    }
}

// ---------------- qbooks_query ----------------

pub struct QBooksQuery {
    pub conn: QBooksConnector,
}

impl QBooksQuery {
    pub fn new() -> Self {
        Self {
            conn: QBooksConnector::new(),
        }
    }
}

impl Default for QBooksQuery {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Tool for QBooksQuery {
    fn name(&self) -> &str {
        "qbooks_query"
    }

    fn description(&self) -> &str {
        "Run a read-only SELECT against QuickBooks Online: Invoice, Customer, Bill or Vendor only. Unpaid invoices are entity=Invoice with where=\"Balance > '0'\"; customers who owe you come from the same rows (CustomerRef + Balance + DueDate). The query is built from validated parts — no free-form SQL, no INSERT/UPDATE/DELETE, max 100 rows per call. Read-only."
    }

    fn schema(&self) -> Value {
        schema_of(
            &[
                ("entity", "string", "Entity to query: Invoice, Customer, Bill or Vendor"),
                ("fields", "array", "Fields to return (default [\"*\"]); bare field names only, e.g. [\"Id\", \"Balance\", \"DueDate\"]"),
                ("where", "string", "Optional WHERE clause, e.g. \"Balance > '0'\" for unpaid invoices; SELECT-only, no semicolons"),
                ("order_by", "string", "Optional ORDER BY, e.g. \"DueDate ASC\" or \"Balance DESC\""),
                ("start_position", "integer", "First row to return, 1-based (default 1)"),
                ("max_results", "integer", "Max rows to return (default 25, max 100)"),
            ],
            &["entity"],
        )
    }

    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let entity = validate_entity(&req_str(&args, "entity")?)?;
        let fields: Vec<String> = match args.get("fields") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(a)) => {
                let fs: Vec<String> = a
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect();
                for f in &fs {
                    if !valid_field(f) {
                        return Err(ToolError::InvalidArgs(format!(
                            "invalid field '{f}' — use '*' or bare field names"
                        )));
                    }
                }
                fs
            }
            Some(_) => {
                return Err(ToolError::InvalidArgs(
                    "fields must be an array of strings".to_string(),
                ));
            }
        };
        let where_clause: Option<String> = match args.get("where") {
            None | Some(Value::Null) => None,
            Some(v) => {
                let w = v.as_str().ok_or_else(|| {
                    ToolError::InvalidArgs("where must be a string".to_string())
                })?;
                validate_clause(w, "where")?;
                Some(w.to_string())
            }
        };
        let order_by: Option<String> = match args.get("order_by") {
            None | Some(Value::Null) => None,
            Some(v) => {
                let o = v.as_str().ok_or_else(|| {
                    ToolError::InvalidArgs("order_by must be a string".to_string())
                })?;
                validate_order_by(o)?;
                Some(o.to_string())
            }
        };
        let start_position = opt_u64(&args, "start_position", 1).max(1);
        let max_results = opt_u64(&args, "max_results", DEFAULT_ROW_LIMIT).clamp(1, MAX_ROW_LIMIT);

        let (rows, total_count) = self
            .conn
            .run_query(
                &entity,
                &fields,
                where_clause.as_deref(),
                order_by.as_deref(),
                start_position,
                max_results,
            )
            .await?;
        let returned = rows.len();
        Ok(serde_json::json!({
            "entity": entity,
            "query": build_query(&entity, &fields, where_clause.as_deref(), order_by.as_deref(), start_position, max_results),
            "rows": rows,
            "returned": returned,
            "total_count": total_count,
        }))
    }
}

// ---------------------------------------------------------------------------
// Tests (all offline — no Intuit network access)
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
                access_token: "access.test".to_string(),
                refresh_token: Some("refresh.test".to_string()),
                expires_at: Some(now_secs() + 3600),
                extra: serde_json::json!({
                    "realm_id": "123145789012345",
                    "environment": "production",
                }),
            },
        )
        .unwrap();
    }

    const COMPANY_FIXTURE: &str = r#"{
      "CompanyInfo": {
        "Id": "123145789012345",
        "CompanyName": "Acme LLC",
        "LegalName": "Acme LLC",
        "Country": "US",
        "Email": {"Address": "books@acme.example"},
        "FiscalYearStartMonth": "January",
        "CompanyAddr": {
          "Line1": "1 Main St",
          "City": "Austin",
          "CountrySubDivisionCode": "TX",
          "PostalCode": "78701",
          "Country": "US"
        },
        "WebAddr": {"URI": "https://acme.example"}
      },
      "time": "2026-11-21T03:00:00-08:00"
    }"#;

    const PL_FIXTURE: &str = r#"{
      "Header": {"ReportName": "ProfitAndLoss", "StartPeriod": "2026-10-01", "EndPeriod": "2026-10-31", "Currency": "USD"},
      "Columns": {"Column": [{"ColTitle": "", "ColType": "Account"}, {"ColTitle": "Total", "ColType": "Money"}]},
      "Rows": {"Row": [
        {"type": "Section", "Header": {"ColData": [{"value": "Income"}]}, "Rows": {"Row": [
          {"type": "Data", "ColData": [{"value": "Sales"}, {"value": "10000.00"}]},
          {"type": "Data", "ColData": [{"value": "Other Income"}, {"value": "500.00"}]}
        ]}, "Summary": {"ColData": [{"value": "Total Income"}, {"value": "10500.00"}]}},
        {"type": "Section", "Header": {"ColData": [{"value": "Expenses"}]}, "Rows": {"Row": [
          {"type": "Data", "ColData": [{"value": "Rent"}, {"value": "2000.00"}]}
        ]}, "Summary": {"ColData": [{"value": "Total Expenses"}, {"value": "2000.00"}]}},
        {"type": "Section", "Header": {"ColData": [{"value": "Net Income"}]}, "Rows": {"Row": []}, "Summary": {"ColData": [{"value": "Net Income"}, {"value": "8500.00"}]}}
      ]}
    }"#;

    const PL_PREV_FIXTURE: &str = r#"{
      "Header": {"ReportName": "ProfitAndLoss", "StartPeriod": "2026-09-01", "EndPeriod": "2026-09-30", "Currency": "USD"},
      "Columns": {"Column": [{"ColTitle": "", "ColType": "Account"}, {"ColTitle": "Total", "ColType": "Money"}]},
      "Rows": {"Row": [
        {"type": "Section", "Header": {"ColData": [{"value": "Income"}]}, "Rows": {"Row": [
          {"type": "Data", "ColData": [{"value": "Sales"}, {"value": "9000.00"}]}
        ]}, "Summary": {"ColData": [{"value": "Total Income"}, {"value": "9000.00"}]}},
        {"type": "Section", "Header": {"ColData": [{"value": "Net Income"}]}, "Rows": {"Row": []}, "Summary": {"ColData": [{"value": "Net Income"}, {"value": "7000.00"}]}}
      ]}
    }"#;

    const AR_FIXTURE: &str = r#"{
      "Header": {"ReportName": "AgedReceivables", "EndPeriod": "2026-11-20", "Currency": "USD"},
      "Columns": {"Column": [
        {"ColTitle": "", "ColType": "Customer"},
        {"ColTitle": "Current", "ColType": "Money"},
        {"ColTitle": "1 - 30", "ColType": "Money"},
        {"ColTitle": "31 - 60", "ColType": "Money"},
        {"ColTitle": "61 - 90", "ColType": "Money"},
        {"ColTitle": "91 and over", "ColType": "Money"},
        {"ColTitle": "Total", "ColType": "Money"}
      ]},
      "Rows": {"Row": [
        {"type": "Data", "ColData": [{"value": "Acme Corp"}, {"value": "100.00"}, {"value": "250.00"}, {"value": "0.00"}, {"value": "0.00"}, {"value": "0.00"}, {"value": "350.00"}]},
        {"type": "Data", "ColData": [{"value": "Beta LLC"}, {"value": "0.00"}, {"value": "0.00"}, {"value": "400.00"}, {"value": "0.00"}, {"value": "50.00"}, {"value": "450.00"}]}
      ], "Summary": {"ColData": [{"value": "Total"}, {"value": "100.00"}, {"value": "250.00"}, {"value": "400.00"}, {"value": "0.00"}, {"value": "50.00"}, {"value": "800.00"}]}}
    }"#;

    const QUERY_FIXTURE: &str = r#"{
      "QueryResponse": {
        "Invoice": [
          {"Id": "1", "Balance": 250.0, "DueDate": "2026-11-15", "CustomerRef": {"value": "1", "name": "Acme Corp"}},
          {"Id": "2", "Balance": 100.0, "DueDate": "2026-11-20", "CustomerRef": {"value": "2", "name": "Beta LLC"}}
        ],
        "startPosition": 1,
        "maxResults": 25,
        "totalCount": 2
      },
      "time": "2026-11-21T03:00:00-08:00"
    }"#;

    const TOKEN_FIXTURE: &str = r#"{
      "token_type": "bearer",
      "expires_in": 3600,
      "access_token": "access.new",
      "refresh_token": "refresh.new",
      "x_refresh_token_expires_in": 8640000
    }"#;

    #[test]
    fn connector_identity() {
        let c = QBooksConnector::new();
        assert_eq!(c.id(), "qbooks");
        assert_eq!(c.name(), "QuickBooks Online");
        assert_eq!(c.auth_kind(), "oauth2");
        assert!(!c.description().is_empty());
        assert!(c.description().contains("Read-only"));
    }

    #[tokio::test]
    async fn connect_url_contains_scope_and_client_id() {
        let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
        let _guard = EnvGuard::set(&[
            ("BOOM_INTUIT_CLIENT_ID", "test-client-id-123"),
            ("BOOM_INTUIT_CLIENT_SECRET", "test-client-secret"),
        ]);
        let url = QBooksConnector::new()
            .connect_url()
            .expect("connect_url with env client id");
        assert!(url.starts_with("https://appcenter.intuit.com/connect/oauth2?"));
        assert!(url.contains("client_id=test-client-id-123"), "url={url}");
        assert!(url.contains("response_type=code"));
        // The accounting scope — Intuit publishes no read-only variant.
        assert!(
            url.contains("com.intuit.quickbooks.accounting"),
            "url={url}"
        );
        assert!(
            url.contains(&urlencode(
                "http://localhost:18080/api/connectors/qbooks/callback"
            )),
            "url={url}"
        );
    }

    #[tokio::test]
    async fn connect_url_requires_client_secret() {
        let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
        let (_dir, _home) = isolated_home(); // no token file to fall back to
        // Client id only — Intuit clients are confidential, so a missing
        // secret must fail here, not at exchange time.
        let _guard = EnvGuard::set(&[("BOOM_INTUIT_CLIENT_ID", "test-client-id-123")]);
        let _guard2 = EnvGuard::unset(&["BOOM_INTUIT_CLIENT_SECRET"]);
        let err = QBooksConnector::new().connect_url().unwrap_err();
        assert!(err.contains("BOOM_INTUIT_CLIENT_SECRET"), "err={err}");
    }

    #[tokio::test]
    async fn connect_url_errors_without_client_id() {
        let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
        let (_dir, _home) = isolated_home(); // no token file to fall back to
        let _guard = EnvGuard::unset(&["BOOM_INTUIT_CLIENT_ID", "BOOM_INTUIT_CLIENT_SECRET"]);
        let err = QBooksConnector::new().connect_url().unwrap_err();
        assert!(err.contains("BOOM_INTUIT_CLIENT_ID"), "err={err}");
    }

    #[tokio::test]
    async fn oauth_authorize_url_uses_dynamic_redirect() {
        let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
        let (_dir, _home) = isolated_home();
        let _guard = EnvGuard::set(&[
            ("BOOM_INTUIT_CLIENT_ID", "test-client-id-123"),
            ("BOOM_INTUIT_CLIENT_SECRET", "test-client-secret"),
        ]);
        let redirect = "http://127.0.0.1:9999/api/connectors/qbooks/oauth/callback";
        let state = "0123456789abcdef0123456789abcdef";
        let url = QBooksConnector::new()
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
        // Exactly one state param — the static builder must not add its own.
        assert_eq!(url.matches("state=").count(), 1, "url={url}");
    }

    #[test]
    fn basic_auth_encodes_client_pair() {
        assert_eq!(
            basic_auth("id", "secret"),
            "Basic aWQ6c2VjcmV0"
        );
    }

    #[test]
    fn schemas_are_valid() {
        let mut reg = ToolRegistry::default();
        QBooksConnector::new().register_tools(&mut reg);
        for name in ["qbooks_company", "qbooks_report", "qbooks_query"] {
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
        assert_eq!(reg.tools_in_toolset("qbooks").len(), 3);
    }

    #[test]
    fn parse_company_info_reads_fields() {
        let body: Value = serde_json::from_str(COMPANY_FIXTURE).unwrap();
        let info = parse_company_info(&body).expect("company info");
        assert_eq!(info.company_id, "123145789012345");
        assert_eq!(info.company_name, "Acme LLC");
        assert_eq!(info.legal_name, "Acme LLC");
        assert_eq!(info.country, "US");
        assert_eq!(info.email, "books@acme.example");
        assert_eq!(info.fiscal_year_start_month, "January");
        assert_eq!(info.address, "1 Main St, Austin, TX, 78701");
        assert_eq!(info.website, "https://acme.example");
        assert!(parse_company_info(&serde_json::json!({})).is_none());
    }

    #[test]
    fn build_query_selects_fields_and_window() {
        let q = build_query(
            "Invoice",
            &["Id".to_string(), "Balance".to_string(), "DueDate".to_string()],
            Some("Balance > '0'"),
            Some("DueDate ASC"),
            1,
            25,
        );
        assert_eq!(
            q,
            "SELECT Id, Balance, DueDate FROM Invoice WHERE Balance > '0' \
             ORDERBY DueDate ASC STARTPOSITION 1 MAXRESULTS 25"
        );
        // No fields / clauses: SELECT * with the paging window.
        assert_eq!(
            build_query("Customer", &[], None, None, 26, 100),
            "SELECT * FROM Customer STARTPOSITION 26 MAXRESULTS 100"
        );
    }

    #[test]
    fn validate_clause_rejects_writes() {
        assert!(validate_clause("Balance > '0'", "where").is_ok());
        assert!(validate_clause("TxnDate >= '2026-01-01' AND Balance > '0'", "where").is_ok());
        for bad in [
            "1=1; DELETE FROM Invoice",
            "Balance > '0' -- comment",
            "Balance > '0' /* x */",
            "Id IN (SELECT Id FROM Customer)",
            "Balance > '0' UNION SELECT * FROM Vendor",
            "x = 1; DROP TABLE Invoice",
        ] {
            assert!(
                validate_clause(bad, "where").is_err(),
                "must reject: {bad}"
            );
        }
        // "select" as a substring of a field name is fine — only whole
        // words count (e.g. a field called SelectedFlag would pass).
        assert!(validate_clause("SelectedFlag = 'true'", "where").is_ok());
    }

    #[test]
    fn validate_entity_and_report_accept_allowlist_only() {
        for ok in ["Invoice", "Customer", "Bill", "Vendor"] {
            assert!(validate_entity(ok).is_ok(), "{ok}");
        }
        for bad in ["Payment", "Estimate", "invoice", ""] {
            assert!(validate_entity(bad).is_err(), "{bad}");
        }
        for ok in ["ProfitAndLoss", "CashFlow", "AgedReceivables"] {
            assert!(validate_report(ok).is_ok(), "{ok}");
        }
        for bad in ["BalanceSheet", "profitandloss", ""] {
            assert!(validate_report(bad).is_err(), "{bad}");
        }
        assert!(validate_accounting_method("Accrual").is_ok());
        assert!(validate_accounting_method("Cash").is_ok());
        assert!(validate_accounting_method("cash").is_err());
    }

    #[test]
    fn validate_order_by_accepts_field_and_direction_only() {
        assert!(validate_order_by("DueDate").is_ok());
        assert!(validate_order_by("Balance DESC").is_ok());
        assert!(validate_order_by("DueDate asc").is_ok());
        assert!(validate_order_by("DueDate UP").is_err());
        assert!(validate_order_by("DueDate; DROP").is_err());
        assert!(validate_order_by("a.b").is_err());
    }

    #[test]
    fn validate_realm_id_accepts_digits_only() {
        assert_eq!(
            validate_realm_id("123145789012345").unwrap(),
            "123145789012345"
        );
        assert_eq!(validate_realm_id("  123  ").unwrap(), "123");
        assert!(validate_realm_id("").is_err());
        assert!(validate_realm_id("123-abc").is_err());
        assert!(validate_realm_id("realm-123").is_err());
    }

    #[test]
    fn parse_pasted_code_reads_all_three_forms() {
        // Full callback URL paste.
        let (code, realm) = parse_pasted_code(
            "http://localhost:18080/api/connectors/qbooks/callback?code=4%2Fabc123&realmId=123145789012345&state=x",
        );
        assert_eq!(code, "4/abc123");
        assert_eq!(realm.as_deref(), Some("123145789012345"));
        // Two-token paste.
        let (code, realm) = parse_pasted_code("4/abc123 123145789012345");
        assert_eq!(code, "4/abc123");
        assert_eq!(realm.as_deref(), Some("123145789012345"));
        // Bare code: no realm.
        let (code, realm) = parse_pasted_code("4/abc123");
        assert_eq!(code, "4/abc123");
        assert_eq!(realm, None);
    }

    #[test]
    fn parse_query_rows_reads_invoices_and_total() {
        let body: Value = serde_json::from_str(QUERY_FIXTURE).unwrap();
        let (rows, total) = parse_query_rows(&body, "Invoice");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["Balance"], serde_json::json!(250.0));
        assert_eq!(rows[0]["CustomerRef"]["name"], serde_json::json!("Acme Corp"));
        assert_eq!(total, Some(2));
        assert_eq!(parse_query_rows(&serde_json::json!({}), "Invoice").0.len(), 0);
    }

    #[test]
    fn parse_report_profit_and_loss_flattens_sections() {
        let body: Value = serde_json::from_str(PL_FIXTURE).unwrap();
        let parsed = parse_report(&body);
        assert_eq!(parsed.columns, vec!["", "Total"]);
        // Income section + 2 data rows + Total Income summary,
        // Expenses section + 1 data row + Total Expenses summary,
        // Net Income section (empty body, header still emitted) +
        // Net Income summary.
        assert_eq!(parsed.rows.len(), 9);
        assert_eq!(parsed.rows[0].kind, "section");
        assert_eq!(parsed.rows[0].label, "Income");
        assert_eq!(parsed.rows[1].label, "Sales");
        assert_eq!(parsed.rows[1].values, vec![Some(10000.0)]);
        assert_eq!(parsed.rows[3].kind, "summary");
        assert_eq!(parsed.rows[3].label, "Total Income");
        assert_eq!(parsed.rows[3].values, vec![Some(10500.0)]);
        // The final summary row is Net Income — the compare anchor.
        assert_eq!(parsed.summary_label, "Net Income");
        assert_eq!(parsed.summary_values, vec![Some(8500.0)]);
        assert_eq!(parse_report(&serde_json::json!({})).rows.len(), 0);
    }

    #[test]
    fn parse_report_aged_receivables_keeps_buckets() {
        let body: Value = serde_json::from_str(AR_FIXTURE).unwrap();
        let parsed = parse_report(&body);
        assert_eq!(
            parsed.columns,
            vec!["", "Current", "1 - 30", "31 - 60", "61 - 90", "91 and over", "Total"]
        );
        assert_eq!(parsed.rows.len(), 3); // 2 customers + grand-total summary
        assert_eq!(parsed.rows[0].label, "Acme Corp");
        assert_eq!(
            parsed.rows[0].values,
            vec![
                Some(100.0),
                Some(250.0),
                Some(0.0),
                Some(0.0),
                Some(0.0),
                Some(350.0)
            ]
        );
        assert_eq!(parsed.summary_label, "Total");
        assert_eq!(
            parsed.summary_values,
            vec![
                Some(100.0),
                Some(250.0),
                Some(400.0),
                Some(0.0),
                Some(50.0),
                Some(800.0)
            ]
        );
    }

    #[test]
    fn pct_change_handles_zero_previous() {
        assert_eq!(pct_change(Some(120.0), Some(100.0)), Some(20.0));
        let down = pct_change(Some(40.0), Some(60.0)).expect("change");
        assert!((down - (-100.0 / 3.0)).abs() < 1e-9, "got {down}");
        assert_eq!(pct_change(Some(10.0), Some(0.0)), None);
        assert_eq!(pct_change(Some(10.0), None), None);
        assert_eq!(pct_change(None, Some(10.0)), None);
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

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn tools_degrade_honestly_when_not_connected() {
        let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
        let (_dir, _home) = isolated_home();

        let err = QBooksCompany::new()
            .execute(serde_json::json!({}))
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::Other(_)), "err={err}");
        assert!(err.to_string().contains("not connected"), "err={err}");

        let err = QBooksReport::new()
            .execute(serde_json::json!({
                "report": "ProfitAndLoss",
                "start_date": "2026-10-01",
                "end_date": "2026-10-31",
            }))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("not connected"), "err={err}");

        let err = QBooksQuery::new()
            .execute(serde_json::json!({ "entity": "Invoice" }))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("not connected"), "err={err}");
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn company_tool_reads_from_mock() {
        let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
        let (_dir, _home) = isolated_home();
        save_test_token().await;
        let (base, handle) = mock_server(vec![(200, COMPANY_FIXTURE)]).await;
        let conn = QBooksConnector::with_api_base(base);
        let info = conn.get_company_info().await.expect("get_company_info");
        assert_eq!(info.company_name, "Acme LLC");
        assert_eq!(info.company_id, "123145789012345");
        let reqs = handle.await.expect("mock done");
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].0, "GET");
        assert!(
            reqs[0]
                .1
                .contains("/v3/company/123145789012345/companyinfo/123145789012345"),
            "path={}",
            reqs[0].1
        );
        assert!(reqs[0].1.contains("minorversion=75"), "path={}", reqs[0].1);
        assert!(
            reqs[0].2.contains("authorization: Bearer access.test"),
            "headers={}",
            reqs[0].2
        );
        assert!(
            !reqs[0].3.contains("access.test"),
            "token must not be in the request body"
        );
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn report_tool_gets_and_compares() {
        let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
        let (_dir, _home) = isolated_home();
        save_test_token().await;
        let (base, handle) = mock_server(vec![(200, PL_FIXTURE), (200, PL_PREV_FIXTURE)]).await;
        // Drive the whole tool (arg parsing, both period calls, the join)
        // against the mock through an injected API base.
        let tool = QBooksReport {
            conn: QBooksConnector::with_api_base(base),
        };
        let out = tool
            .execute(serde_json::json!({
                "report": "ProfitAndLoss",
                "start_date": "2026-10-01",
                "end_date": "2026-10-31",
                "compare": true,
            }))
            .await
            .expect("report tool with compare");
        assert_eq!(out["summary"]["label"], serde_json::json!("Net Income"));
        assert_eq!(out["summary"]["values"], serde_json::json!([8500.0]));
        assert_eq!(out["summary_prev"]["values"], serde_json::json!([7000.0]));
        // 7000 -> 8500 = +21.43% >= 20% -> moved.
        assert_eq!(out["moved"], serde_json::json!(true));
        let change = out["summary_change_pct"][0].as_f64().expect("change pct");
        assert!((change - 150.0 / 7.0).abs() < 1e-9, "change={change}");
        assert_eq!(out["compared_with"]["start_date"], serde_json::json!("2026-08-31"));
        assert_eq!(out["compared_with"]["end_date"], serde_json::json!("2026-09-30"));
        let reqs = handle.await.expect("mock done");
        assert_eq!(reqs.len(), 2);
        for (method, path, headers, _body) in &reqs {
            assert_eq!(method, "GET");
            assert!(
                path.contains("/v3/company/123145789012345/reports/ProfitAndLoss"),
                "path={path}"
            );
            assert!(path.contains("minorversion=75"), "path={path}");
            assert!(path.contains("accounting_method=Accrual"), "path={path}");
            assert!(
                headers.contains("authorization: Bearer access.test"),
                "headers={headers}"
            );
        }
        // Current period first, previous period second.
        assert!(
            reqs[0].1.contains("start_date=2026-10-01"),
            "path={}",
            reqs[0].1
        );
        assert!(
            reqs[0].1.contains("end_date=2026-10-31"),
            "path={}",
            reqs[0].1
        );
        assert!(
            reqs[1].1.contains("start_date=2026-08-31"),
            "path={}",
            reqs[1].1
        );
        assert!(
            reqs[1].1.contains("end_date=2026-09-30"),
            "path={}",
            reqs[1].1
        );
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn aged_receivables_uses_report_date() {
        let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
        let (_dir, _home) = isolated_home();
        save_test_token().await;
        let (base, handle) = mock_server(vec![(200, AR_FIXTURE)]).await;
        let tool = QBooksReport {
            conn: QBooksConnector::with_api_base(base),
        };
        let out = tool
            .execute(serde_json::json!({
                "report": "AgedReceivables",
                "start_date": "2026-11-01",
                "end_date": "2026-11-20",
            }))
            .await
            .expect("aged receivables report");
        // Grand-total summary across the buckets.
        assert_eq!(out["summary"]["values"], serde_json::json!([100.0, 250.0, 400.0, 0.0, 50.0, 800.0]));
        let reqs = handle.await.expect("mock done");
        assert_eq!(reqs.len(), 1);
        // As-of report: report_date=end_date, no start_date/end_date.
        assert!(
            reqs[0].1.contains("report_date=2026-11-20"),
            "path={}",
            reqs[0].1
        );
        assert!(!reqs[0].1.contains("start_date="), "path={}", reqs[0].1);
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn query_tool_builds_select_only() {
        let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
        let (_dir, _home) = isolated_home();
        save_test_token().await;
        let (base, handle) = mock_server(vec![(200, QUERY_FIXTURE)]).await;
        let tool = QBooksQuery {
            conn: QBooksConnector::with_api_base(base),
        };
        let out = tool
            .execute(serde_json::json!({
                "entity": "Invoice",
                "fields": ["Id", "Balance", "DueDate"],
                "where": "Balance > '0'",
                "order_by": "DueDate ASC",
            }))
            .await
            .expect("query tool");
        assert_eq!(out["returned"], serde_json::json!(2));
        assert_eq!(out["total_count"], serde_json::json!(2));
        assert_eq!(out["rows"].as_array().unwrap().len(), 2);
        let reqs = handle.await.expect("mock done");
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].0, "GET");
        assert!(
            reqs[0].1.contains("/v3/company/123145789012345/query?query="),
            "path={}",
            reqs[0].1
        );
        assert!(reqs[0].1.contains("minorversion=75"), "path={}", reqs[0].1);
        // The query string is URL-encoded on the wire; decode to check it.
        let decoded = percent_decode(&reqs[0].1);
        assert!(
            decoded.contains("SELECT Id, Balance, DueDate FROM Invoice WHERE Balance > '0' ORDERBY DueDate ASC STARTPOSITION 1 MAXRESULTS 25"),
            "path={}",
            reqs[0].1
        );
        assert!(
            !decoded.to_ascii_lowercase().contains("insert"),
            "no writes on the wire"
        );
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn query_tool_rejects_bad_entity_and_clauses() {
        let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
        let (_dir, _home) = isolated_home();
        save_test_token().await;
        // Bad entity — no HTTP call is made.
        let err = QBooksQuery::new()
            .execute(serde_json::json!({ "entity": "Payment" }))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("unsupported entity"), "err={err}");
        // Write in the WHERE clause.
        let err = QBooksQuery::new()
            .execute(serde_json::json!({
                "entity": "Invoice",
                "where": "1=1; DELETE FROM Invoice",
            }))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("forbidden"), "err={err}");
        // Bad field.
        let err = QBooksQuery::new()
            .execute(serde_json::json!({
                "entity": "Invoice",
                "fields": ["Balance; DROP"],
            }))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("invalid field"), "err={err}");
        // Bad order by.
        let err = QBooksQuery::new()
            .execute(serde_json::json!({
                "entity": "Invoice",
                "order_by": "DueDate SIDEWAYS",
            }))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("order_by"), "err={err}");
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn report_tool_rejects_bad_report_and_dates() {
        let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
        let (_dir, _home) = isolated_home();
        save_test_token().await;
        let err = QBooksReport::new()
            .execute(serde_json::json!({
                "report": "BalanceSheet",
                "start_date": "2026-10-01",
                "end_date": "2026-10-31",
            }))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("unsupported report"), "err={err}");
        let err = QBooksReport::new()
            .execute(serde_json::json!({
                "report": "ProfitAndLoss",
                "start_date": "31-10-2026",
                "end_date": "2026-10-31",
            }))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("YYYY-MM-DD"), "err={err}");
        let err = QBooksReport::new()
            .execute(serde_json::json!({
                "report": "ProfitAndLoss",
                "start_date": "2026-10-31",
                "end_date": "2026-10-01",
            }))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("after end_date"), "err={err}");
        let err = QBooksReport::new()
            .execute(serde_json::json!({
                "report": "ProfitAndLoss",
                "start_date": "2026-10-01",
                "end_date": "2026-10-31",
                "accounting_method": "cash",
            }))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("accounting_method"), "err={err}");
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn exchange_stores_realm_and_rotates_refresh_token() {
        let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
        let (_dir, _home) = isolated_home();
        let _guard = EnvGuard::set(&[
            ("BOOM_INTUIT_CLIENT_ID", "test-client-id-123"),
            ("BOOM_INTUIT_CLIENT_SECRET", "test-client-secret"),
        ]);
        let (base, handle) = mock_server(vec![(200, TOKEN_FIXTURE)]).await;
        let mut conn = QBooksConnector::with_api_base(base.clone());
        conn = conn.with_token_url(format!("{base}/oauth2/v1/tokens/bearer"));
        conn.exchange_code_with_callback(
            "auth-code-1",
            "http://localhost:18080/api/connectors/qbooks/callback",
            Some("123145789012345"),
        )
        .await
        .expect("exchange with realm");
        let tok = load_token(CONNECTOR_ID).expect("token saved");
        assert_eq!(tok.access_token, "access.new");
        assert_eq!(tok.refresh_token.as_deref(), Some("refresh.new"));
        assert_eq!(
            tok.extra.get("realm_id").and_then(Value::as_str),
            Some("123145789012345")
        );
        assert_eq!(
            tok.extra.get("environment").and_then(Value::as_str),
            Some("production")
        );
        let reqs = handle.await.expect("mock done");
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].0, "POST");
        assert_eq!(reqs[0].1, "/oauth2/v1/tokens/bearer");
        // Token endpoint uses Basic auth with the client pair.
        assert!(
            reqs[0].2.contains("authorization: Basic"),
            "headers={}",
            reqs[0].2
        );
        let expected_basic = basic_auth("test-client-id-123", "test-client-secret");
        assert!(
            reqs[0].2.contains(&expected_basic),
            "headers={}",
            reqs[0].2
        );
        assert!(
            reqs[0].3.contains("grant_type=authorization_code"),
            "body={}",
            reqs[0].3
        );
        assert!(reqs[0].3.contains("code=auth-code-1"), "body={}", reqs[0].3);
        assert!(
            !reqs[0].3.contains("test-client-secret"),
            "secret must travel in the header, not the body"
        );
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn exchange_without_realm_refuses_before_http() {
        let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
        let (_dir, _home) = isolated_home();
        let _guard = EnvGuard::set(&[
            ("BOOM_INTUIT_CLIENT_ID", "test-client-id-123"),
            ("BOOM_INTUIT_CLIENT_SECRET", "test-client-secret"),
        ]);
        let mut conn = QBooksConnector::new();
        // No realm id: no HTTP call happens, the error says why.
        let err = conn
            .exchange_code_with_callback(
                "auth-code-1",
                "http://localhost:18080/api/connectors/qbooks/callback",
                None,
            )
            .await
            .unwrap_err();
        assert!(err.contains("realmId"), "err={err}");
        assert!(load_token(CONNECTOR_ID).is_none());
        // The plain redirect path (no realm) fails the same way.
        let err = conn
            .exchange_code_with_redirect(
                "auth-code-1",
                "http://localhost:18080/api/connectors/qbooks/callback",
            )
            .await
            .unwrap_err();
        assert!(err.contains("realmId"), "err={err}");
        // The manual paste flow with a bare code fails the same way.
        let err = conn.exchange_code("auth-code-1").await.unwrap_err();
        assert!(err.contains("realmId"), "err={err}");
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn refresh_uses_basic_auth_and_stores_new_refresh_token() {
        let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
        let (_dir, _home) = isolated_home();
        let _guard = EnvGuard::set(&[
            ("BOOM_INTUIT_CLIENT_ID", "test-client-id-123"),
            ("BOOM_INTUIT_CLIENT_SECRET", "test-client-secret"),
        ]);
        save_token(
            CONNECTOR_ID,
            &ConnectorToken {
                access_token: "access.old".to_string(),
                refresh_token: Some("refresh.old".to_string()),
                expires_at: Some(now_secs() - 10), // expired: forces refresh
                extra: serde_json::json!({
                    "realm_id": "123145789012345",
                    "environment": "production",
                }),
            },
        )
        .unwrap();
        let (base, handle) = mock_server(vec![(200, TOKEN_FIXTURE)]).await;
        let conn = QBooksConnector::with_api_base(base.clone())
            .with_token_url(format!("{base}/oauth2/v1/tokens/bearer"));
        let fresh = conn.refresh(&load_token(CONNECTOR_ID).unwrap()).await;
        let fresh = fresh.expect("refresh");
        assert_eq!(fresh, "access.new");
        // The rotated refresh token is stored (Intuit rotates on use).
        let tok = load_token(CONNECTOR_ID).expect("token saved");
        assert_eq!(tok.refresh_token.as_deref(), Some("refresh.new"));
        let reqs = handle.await.expect("mock done");
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].0, "POST");
        assert!(reqs[0].3.contains("grant_type=refresh_token"), "body={}", reqs[0].3);
        assert!(reqs[0].3.contains("refresh_token=refresh.old"), "body={}", reqs[0].3);
        assert!(
            reqs[0]
                .2
                .contains(&basic_auth("test-client-id-123", "test-client-secret")),
            "headers={}",
            reqs[0].2
        );
    }
}
