//! Social connector — one connector for Facebook, Instagram and Threads,
//! all through the Meta Graph API.
//!
//! Target path: `crates/boom-core/src/connectors/social.rs`
//! (registered from `crates/boom-core/src/connectors/mod.rs` by the coordinator).
//!
//! # Auth
//! Standard Meta OAuth2 authorization-code flow. Two ways to complete it:
//!
//! * **One-click (preferred):** the server builds the consent URL with
//!   [`Connector::oauth_authorize_url`], pointing the redirect at its own
//!   `/api/connectors/social/oauth/callback` (state-verified, single-use —
//!   see `crate::server::oauth_state`), and
//!   [`Connector::exchange_code_with_redirect`] finishes the exchange when
//!   Facebook redirects back. Bots can mint the same link for the user
//!   with the `social_connect_link` tool. Register
//!   `http://127.0.0.1:<boom-port>/api/connectors/social/oauth/callback`
//!   in the Meta app's *Valid OAuth Redirect URIs*.
//! * **Manual paste (fallback):** open the URL from
//!   [`Connector::connect_url`] (redirect defaults to
//!   `https://www.facebook.com/connect/login_success.html`, overridable via
//!   `BOOM_META_REDIRECT_URI`), authorize, copy the `code` out of the
//!   redirected URL, and Boom calls [`Connector::exchange_code`] with it.
//!
//! Either way the app credentials come from `BOOM_META_CLIENT_ID` /
//! `BOOM_META_CLIENT_SECRET` or from the client saved in Settings (see
//! `load_oauth_client`), and the short-lived token is automatically
//! upgraded to a 60-day long-lived token whenever the client secret is
//! available.
//!
//! **Threads** uses its own OAuth flow (different authorize/token hosts and
//! scopes). Build that URL with [`build_threads_connect_url`] (see REPORT.md),
//! complete it in the browser, then exchange the resulting code with the same
//! `exchange_code` — the connector tries the Facebook token endpoint first
//! and the Threads endpoint second, so the right provider is picked
//! automatically (`BOOM_META_PROVIDER=threads` forces Threads-first).
//!
//! The token is stored at `$BOOM_HOME/connectors/social.json` (mode 0600)
//! via the shared `super::` helpers. `extra` carries
//! `{provider, user_id, name, client_id, obtained_at}`. Tokens are never
//! logged; the shared [`ConnectorToken`]'s `Debug` redacts the secret
//! (asserted in the tests below).
//!
//! A transient `BOOM_META_ACCESS_TOKEN` env var (plus optional
//! `BOOM_META_PROVIDER` / `BOOM_META_USER_ID`) is honoured when no token file
//! exists — useful for headless setups. It is never persisted.
//!
//! # Scope (deliberately narrow)
//! The three tools only ever touch **your own** account and Pages: read your
//! profile, read your own recent posts, publish as you / your Page. They
//! cannot read anyone else's feed, search users, or manage comments.
//!
//! # Assumptions about `super`
//! (the framework worker owns `connectors/mod.rs`):
//! * `super::{Connector, ConnectorToken, load_token, save_token, delete_token}`
//!   exist with the signatures from the shared contract.
//! * `ConnectorToken { access_token: String, refresh_token: Option<String>,
//!   expires_at: Option<i64>, extra: serde_json::Value }`.
//! * `load_token` / `save_token` honour `$BOOM_HOME` (env) for the file dir,
//!   and `load_token` returns `Ok(None)` when the file is absent.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use serde_json::Value;

use super::{
    delete_token, load_oauth_client, load_token, save_token, Connector, ConnectorToken,
};
use crate::tools::http::client;
use crate::tools::{opt_u64, req_str, schema_of, ssrf_check_url, Tool, ToolError};

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

/// Connector id: token file name under `$BOOM_HOME/connectors/`.
const CONNECTOR_ID: &str = "social";

const FB_GRAPH: &str = "https://graph.facebook.com/v18.0";
const FB_OAUTH_DIALOG: &str = "https://www.facebook.com/v18.0/dialog/oauth";
const FB_TOKEN_URL: &str = "https://graph.facebook.com/v18.0/oauth/access_token";
const THREADS_GRAPH: &str = "https://graph.threads.net/v1.0";
#[allow(dead_code)]
const THREADS_OAUTH_DIALOG: &str = "https://www.threads.net/oauth/authorize";
const THREADS_TOKEN_URL: &str = "https://graph.threads.net/oauth/access_token";
const THREADS_LONG_LIVED_URL: &str = "https://graph.threads.net/access_token";

/// Scopes requested by the Facebook/Instagram OAuth URL.
const SCOPES: &str =
    "pages_read_engagement,pages_manage_posts,instagram_basic,instagram_content_publish";
/// Scopes for the Threads OAuth URL (separate flow — see REPORT.md).
#[allow(dead_code)]
const THREADS_SCOPES: &str = "threads_basic,threads_content_publish";

/// Every Meta HTTP call (OAuth + Graph) gets this deadline.
const HTTP_TIMEOUT: Duration = Duration::from_secs(30);

/// Honest-degrade message returned by every tool while not connected.
const NOT_CONNECTED_MSG: &str = "social is not connected — open Settings → Connectors to connect";

/// Threads text posts are limited to 500 characters by the API.
const THREADS_MAX_CHARS: usize = 500;

// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Minimal percent-encoder for OAuth query/form values (no extra deps).
fn urlencode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Which Meta network a tool call targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SocialProvider {
    Facebook,
    Instagram,
    Threads,
}

impl SocialProvider {
    fn from_str(s: &str) -> Result<Self, ToolError> {
        match s.to_ascii_lowercase().as_str() {
            "facebook" | "fb" => Ok(Self::Facebook),
            "instagram" | "ig" => Ok(Self::Instagram),
            "threads" => Ok(Self::Threads),
            other => Err(ToolError::InvalidArgs(format!(
                "unknown provider '{other}' — expected \"facebook\", \"instagram\" or \"threads\""
            ))),
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Facebook => "facebook",
            Self::Instagram => "instagram",
            Self::Threads => "threads",
        }
    }
}

/// Meta App ID: env first, then the `extra.client_id` saved by a previous
/// exchange (keeps `connect_url` working if the env var is later removed).
fn client_id() -> Option<String> {
    if let Ok(v) = std::env::var("BOOM_META_CLIENT_ID") {
        if !v.trim().is_empty() {
            return Some(v);
        }
    }
    // Client saved through Settings (POST /api/connectors/social/oauth/config).
    if let Some((id, _)) = load_oauth_client(CONNECTOR_ID) {
        if !id.trim().is_empty() {
            return Some(id);
        }
    }
    load_token(CONNECTOR_ID).and_then(|t| {
        t.extra
            .get("client_id")
            .and_then(Value::as_str)
            .map(str::to_string)
    })
}

/// Meta App Secret: env first, then the client saved through Settings
/// (`save_oauth_client` keeps it in the connectors vault file, mode 0600).
fn client_secret() -> Option<String> {
    if let Ok(v) = std::env::var("BOOM_META_CLIENT_SECRET") {
        if !v.trim().is_empty() {
            return Some(v);
        }
    }
    load_oauth_client(CONNECTOR_ID).and_then(|(_, s)| {
        if s.trim().is_empty() {
            None
        } else {
            Some(s)
        }
    })
}

/// Shared "no Meta app yet" guidance for every connect entry point.
fn meta_app_not_configured() -> String {
    "Meta app not configured: set BOOM_META_CLIENT_ID and BOOM_META_CLIENT_SECRET \
     (create an app at https://developers.facebook.com/apps and add Facebook Login), \
     then retry. See the social connector docs."
        .to_string()
}

/// Redirect URI registered in the Meta app ("Valid OAuth Redirect URIs").
/// The default shows the authorization code in the URL bar for manual copy.
fn redirect_uri() -> String {
    std::env::var("BOOM_META_REDIRECT_URI")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| "https://www.facebook.com/connect/login_success.html".to_string())
}

/// Pure constructor for the Facebook/Instagram OAuth consent URL.
/// `state` is the server-minted single-use CSRF token of the one-click
/// flow; the manual-paste flow passes `None` (Facebook does not require
/// it there, and the pasted code is bound by the redirect URI instead).
pub(crate) fn build_connect_url(client_id: &str, redirect: &str, state: Option<&str>) -> String {
    let mut url = format!(
        "{FB_OAUTH_DIALOG}?client_id={}&redirect_uri={}&response_type=code&scope={}",
        urlencode(client_id),
        urlencode(redirect),
        urlencode(SCOPES),
    );
    if let Some(state) = state {
        url.push_str(&format!("&state={}", urlencode(state)));
    }
    url
}

/// Pure constructor for the Threads OAuth consent URL (separate flow —
/// different host, scopes and token endpoint).
#[allow(dead_code)]
pub(crate) fn build_threads_connect_url(client_id: &str, redirect: &str) -> String {
    format!(
        "{THREADS_OAUTH_DIALOG}?client_id={}&redirect_uri={}&response_type=code&scope={}",
        urlencode(client_id),
        urlencode(redirect),
        urlencode(THREADS_SCOPES),
    )
}

/// Loaded token; honest-degrade when absent. A transient
/// `BOOM_META_ACCESS_TOKEN` env var is honoured when no token file exists.
fn stored_token() -> Result<ConnectorToken, ToolError> {
    if let Some(tok) = load_token(CONNECTOR_ID) {
        if !tok.access_token.trim().is_empty() {
            return Ok(tok);
        }
    }
    if let Ok(v) = std::env::var("BOOM_META_ACCESS_TOKEN") {
        if !v.trim().is_empty() {
            let provider =
                std::env::var("BOOM_META_PROVIDER").unwrap_or_else(|_| "facebook".to_string());
            let user_id = std::env::var("BOOM_META_USER_ID").unwrap_or_default();
            return Ok(ConnectorToken {
                access_token: v,
                refresh_token: None,
                expires_at: None,
                extra: serde_json::json!({
                    "provider": provider,
                    "user_id": user_id,
                    "transient": true,
                }),
            });
        }
    }
    Err(ToolError::Other(NOT_CONNECTED_MSG.to_string()))
}

fn token_user_id(tok: &ConnectorToken) -> Result<String, ToolError> {
    tok.extra
        .get("user_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .ok_or_else(|| {
            ToolError::Other("social token has no user id stored — reconnect the connector".to_string())
        })
}

/// Clamp the `limit` arg into the documented 1–25 range.
fn normalize_limit(v: u64) -> u64 {
    v.clamp(1, 25)
}

// ---------------------------------------------------------------------------
// Graph API plumbing
// ---------------------------------------------------------------------------

/// Meta's error envelope → honest ToolError. Code 190 (bad/expired token)
/// points at reconnecting instead of retrying. Never includes the token.
fn meta_http_error(status: u16, json: &Value) -> ToolError {
    let err = json.get("error");
    let message = err
        .and_then(|e| e.get("message"))
        .and_then(Value::as_str)
        .unwrap_or("unknown Meta API error");
    let code = err.and_then(|e| e.get("code")).and_then(Value::as_i64);
    let code_str = code.map(|c| format!(", code {c}")).unwrap_or_default();
    if code == Some(190) {
        return ToolError::Other(format!(
            "Meta: invalid or expired access token — reconnect the Social connector (Settings → Connectors). Detail: {message}"
        ));
    }
    ToolError::Http(format!(
        "Meta API error (HTTP {status}{code_str}): {message}"
    ))
}

/// OAuth token-endpoint error envelope → String.
fn oauth_error(kind: &str, json: &Value) -> String {
    let desc = json
        .get("error_description")
        .or_else(|| json.get("error").and_then(|e| e.get("message")))
        .or_else(|| json.get("error"))
        .and_then(Value::as_str)
        .unwrap_or("unknown OAuth error");
    format!("Meta {kind} OAuth failed: {desc}")
}

async fn parse_graph_response(resp: reqwest::Response) -> Result<Value, ToolError> {
    let status = resp.status().as_u16();
    let text = resp
        .text()
        .await
        .map_err(|e| ToolError::Http(format!("reading Meta response failed: {e}")))?;
    let json: Value = serde_json::from_str(&text).map_err(|e| {
        let preview: String = text.chars().take(200).collect();
        ToolError::Http(format!("Meta API returned non-JSON ({e}): {preview}"))
    })?;
    if !(200..300).contains(&status) {
        return Err(meta_http_error(status, &json));
    }
    Ok(json)
}

/// GET `base + path` with query params + access token. SSRF-guarded (same
/// guard as the other tools), 30s timeout.
async fn graph_get(
    base: &str,
    path: &str,
    params: &[(&str, &str)],
    token: &str,
) -> Result<Value, ToolError> {
    let mut all: Vec<(String, String)> = params
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    all.push(("access_token".to_string(), token.to_string()));
    let query = all
        .iter()
        .map(|(k, v)| format!("{}={}", urlencode(k), urlencode(v)))
        .collect::<Vec<_>>()
        .join("&");
    let url = format!("{base}{path}?{query}");
    ssrf_check_url(&url).await?;
    let resp = client()
        .get(&url)
        .timeout(HTTP_TIMEOUT)
        .send()
        .await
        .map_err(|e| ToolError::Http(format!("Meta API request failed: {e}")))?;
    parse_graph_response(resp).await
}

/// POST form-encoded `base + path`, access token as a query param.
async fn graph_post(
    base: &str,
    path: &str,
    form: &[(&str, &str)],
    token: &str,
) -> Result<Value, ToolError> {
    let url = format!("{base}{path}?access_token={}", urlencode(token));
    ssrf_check_url(&url).await?;
    let body = form
        .iter()
        .map(|(k, v)| format!("{}={}", urlencode(k), urlencode(v)))
        .collect::<Vec<_>>()
        .join("&");
    let resp = client()
        .post(&url)
        .timeout(HTTP_TIMEOUT)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(body)
        .send()
        .await
        .map_err(|e| ToolError::Http(format!("Meta API request failed: {e}")))?;
    parse_graph_response(resp).await
}

// ---------------------------------------------------------------------------
// Pure response parsers (unit-testable, no network)
// ---------------------------------------------------------------------------

/// (id, display name) from a profile response. Threads uses `username`;
/// Facebook/Instagram prefer `name` with a `username` fallback.
fn parse_profile(_provider: SocialProvider, v: &Value) -> Result<(String, String), ToolError> {
    let id = v
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| ToolError::Http("profile response has no 'id'".to_string()))?;
    let name = v
        .get("name")
        .or_else(|| v.get("username"))
        .and_then(Value::as_str)
        .unwrap_or("");
    Ok((id.to_string(), name.to_string()))
}

#[derive(Debug)]
struct PostView {
    id: String,
    text: String,
    created: String,
    permalink: String,
}

/// Normalize a posts/media list into a uniform view. Items without an `id`
/// are skipped; missing text/date/link become empty strings (never an error).
fn parse_post_list(provider: SocialProvider, v: &Value) -> Result<Vec<PostView>, ToolError> {
    let data = v
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| ToolError::Http("posts response has no 'data' array".to_string()))?;
    let mut out = Vec::with_capacity(data.len());
    for item in data {
        let id = item
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if id.is_empty() {
            continue;
        }
        let (text, created, permalink) = match provider {
            SocialProvider::Facebook => (
                item.get("message").and_then(Value::as_str).unwrap_or(""),
                item
                    .get("created_time")
                    .and_then(Value::as_str)
                    .unwrap_or(""),
                item
                    .get("permalink_url")
                    .and_then(Value::as_str)
                    .unwrap_or(""),
            ),
            SocialProvider::Instagram => (
                item.get("caption").and_then(Value::as_str).unwrap_or(""),
                item.get("timestamp").and_then(Value::as_str).unwrap_or(""),
                item.get("permalink").and_then(Value::as_str).unwrap_or(""),
            ),
            SocialProvider::Threads => (
                item.get("text").and_then(Value::as_str).unwrap_or(""),
                item.get("timestamp").and_then(Value::as_str).unwrap_or(""),
                item.get("permalink").and_then(Value::as_str).unwrap_or(""),
            ),
        };
        out.push(PostView {
            id,
            text: text.to_string(),
            created: created.to_string(),
            permalink: permalink.to_string(),
        });
    }
    Ok(out)
}

struct PageInfo {
    id: String,
    name: String,
    /// Page access token from `/me/accounts` — required for publishing as
    /// the Page (Meta rejects a bare user token on `/{page-id}/feed`).
    access_token: Option<String>,
}

fn parse_pages(v: &Value) -> Result<Vec<PageInfo>, ToolError> {
    let data = v
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| ToolError::Http("pages response has no 'data' array".to_string()))?;
    let mut out = Vec::with_capacity(data.len());
    for p in data {
        if let Some(id) = p.get("id").and_then(Value::as_str) {
            out.push(PageInfo {
                id: id.to_string(),
                name: p
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                access_token: p
                    .get("access_token")
                    .and_then(Value::as_str)
                    .map(str::to_string),
            });
        }
    }
    Ok(out)
}

/// (ig_user_id, username) pairs linked to the user's Pages.
fn parse_linked_ig(v: &Value) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if let Some(pages) = v.get("data").and_then(Value::as_array) {
        for p in pages {
            if let Some(ig) = p.get("instagram_business_account") {
                if let Some(id) = ig.get("id").and_then(Value::as_str) {
                    let username = ig
                        .get("username")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    out.push((id.to_string(), username));
                }
            }
        }
    }
    out
}

/// Pick a Page id: an explicit hint wins (and must match); a single page is
/// auto-picked; anything else is an honest, actionable error — never a silent
/// guess. `purpose` reads like "post as" / "read posts from".
fn select_page(
    pages: &[PageInfo],
    hint: Option<&str>,
    purpose: &str,
) -> Result<String, ToolError> {
    if let Some(h) = hint.map(str::trim).filter(|s| !s.is_empty()) {
        return pages
            .iter()
            .find(|p| p.id == h)
            .map(|p| p.id.clone())
            .ok_or_else(|| {
                ToolError::InvalidArgs(format!(
                    "page_id '{h}' is not among your Pages ({})",
                    pages
                        .iter()
                        .map(|p| format!("{} ({})", p.name, p.id))
                        .collect::<Vec<_>>()
                        .join(", ")
                ))
            });
    }
    match pages {
        [] => Err(ToolError::Other(
            "no Facebook Pages found for this account — create a Page, or grant the \
             'pages_manage_posts' / 'pages_read_engagement' permissions, then reconnect"
                .to_string(),
        )),
        [p] => Ok(p.id.clone()),
        _ => Err(ToolError::Other(format!(
            "multiple Facebook Pages found ({}); pass \"page_id\" to choose which one to {purpose}",
            pages
                .iter()
                .map(|p| format!("{} ({})", p.name, p.id))
                .collect::<Vec<_>>()
                .join(", ")
        ))),
    }
}

// ---------------------------------------------------------------------------
// Page / Instagram account resolution
// ---------------------------------------------------------------------------

/// (page_id, page_access_token) for publishing. Meta requires the Page's own
/// access token on `/{page-id}/feed` — a bare user token is rejected — so we
/// always look the page up in `/me/accounts` to get its token.
async fn resolve_page_for_post(
    tok: &ConnectorToken,
    hint: Option<&str>,
) -> Result<(String, String), ToolError> {
    let hint = hint
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            tok.extra
                .get("page_id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .or_else(|| {
            std::env::var("BOOM_META_PAGE_ID")
                .ok()
                .filter(|v| !v.trim().is_empty())
        });
    let v = graph_get(
        FB_GRAPH,
        "/me/accounts",
        &[("fields", "id,name,access_token"), ("limit", "25")],
        &tok.access_token,
    )
    .await?;
    let pages = parse_pages(&v)?;
    let id = select_page(&pages, hint.as_deref(), "post as")?;
    let page = pages
        .iter()
        .find(|p| p.id == id)
        .expect("selected page comes from the same list");
    // Fall back to the user token if Meta omitted the page token; the API
    // will then fail honestly with a clear permission error.
    let page_token = page
        .access_token
        .clone()
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| tok.access_token.clone());
    Ok((id, page_token))
}

/// Instagram Business/Creator account id: explicit arg → stored extra →
/// env → auto-discover from the Pages' linked accounts.
async fn resolve_ig_user_id(
    tok: &ConnectorToken,
    hint: Option<&str>,
) -> Result<String, ToolError> {
    if let Some(h) = hint.map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(h.to_string());
    }
    if let Some(id) = tok
        .extra
        .get("ig_user_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        return Ok(id.to_string());
    }
    if let Ok(id) = std::env::var("BOOM_META_IG_USER_ID") {
        if !id.trim().is_empty() {
            return Ok(id);
        }
    }
    let v = graph_get(
        FB_GRAPH,
        "/me/accounts",
        &[
            ("fields", "instagram_business_account{id,username},name"),
            ("limit", "25"),
        ],
        &tok.access_token,
    )
    .await?;
    let linked = parse_linked_ig(&v);
    match linked.first() {
        Some((id, _)) => Ok(id.clone()),
        None => Err(ToolError::Other(
            "no Instagram Business/Creator account is linked to your Facebook Pages — \
             link one at business.facebook.com, or pass \"ig_user_id\" / set BOOM_META_IG_USER_ID"
                .to_string(),
        )),
    }
}

/// Where Facebook reads come from: a Page when one is configured or
/// unambiguous, otherwise the user's own profile posts (`/{user-id}/posts` —
/// note this needs the `user_posts` permission, which requires Meta app
/// review; the API error says so honestly when it is missing).
enum FacebookReadTarget {
    Page(String),
    Me,
}

async fn facebook_read_target(tok: &ConnectorToken) -> Result<FacebookReadTarget, ToolError> {
    let hint = tok
        .extra
        .get("page_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            std::env::var("BOOM_META_PAGE_ID")
                .ok()
                .filter(|v| !v.trim().is_empty())
        });
    let v = graph_get(
        FB_GRAPH,
        "/me/accounts",
        &[("fields", "id,name"), ("limit", "25")],
        &tok.access_token,
    )
    .await?;
    let pages = parse_pages(&v)?;
    if pages.is_empty() && hint.is_none() {
        return Ok(FacebookReadTarget::Me);
    }
    select_page(&pages, hint.as_deref(), "read posts from")
        .map(FacebookReadTarget::Page)
}

// ---------------------------------------------------------------------------
// Connector
// ---------------------------------------------------------------------------

/// Social connector. Stateless — the token is reloaded from the token file on
/// every call so concurrent processes see fresh credentials.
#[derive(Debug, Default)]
pub struct SocialConnector;

impl SocialConnector {
    pub fn new() -> Self {
        Self
    }

    /// Shared exchange behind `exchange_code` (manual paste; presents
    /// the configured/default redirect) and `exchange_code_with_redirect`
    /// (one-click; presents the server callback URI the code was issued
    /// for — Meta requires a byte-identical match).
    async fn exchange_code_at(&mut self, code: &str, redirect: &str) -> Result<(), String> {
        let code = code.trim();
        if code.is_empty() {
            return Err("authorization code is empty".to_string());
        }
        let cid = client_id().ok_or_else(|| {
            "Meta app not configured: set BOOM_META_CLIENT_ID and BOOM_META_CLIENT_SECRET \
             (create an app at https://developers.facebook.com/apps, add Facebook Login). \
             See the social connector docs."
                .to_string()
        })?;
        let secret = client_secret();
        let hint = std::env::var("BOOM_META_PROVIDER")
            .unwrap_or_default()
            .to_ascii_lowercase();
        // Threads codes only work at graph.threads.net; Facebook/Instagram
        // codes only at graph.facebook.com. Try in hint order.
        let order: &[&str] = if hint == "threads" {
            &["threads", "facebook"]
        } else {
            &["facebook", "threads"]
        };
        let mut last_err = String::new();
        for kind in order {
            match self
                .exchange_with(kind, code, &cid, secret.as_deref(), redirect)
                .await
            {
                Ok(token) => {
                    save_token(CONNECTOR_ID, &token)
                        .map_err(|e| format!("failed saving social token: {e}"))?;
                    return Ok(());
                }
                Err(e) => last_err = e,
            }
        }
        Err(format!(
            "code exchange failed (tried the facebook and threads token endpoints): {last_err}"
        ))
    }

    /// Exchange the authorization `code` at one token endpoint
    /// (`kind` = "facebook" | "threads"), upgrade to a 60-day long-lived
    /// token when the client secret is available, probe `/me` to verify, and
    /// return the token ready to store.
    async fn exchange_with(
        &self,
        kind: &str,
        code: &str,
        cid: &str,
        secret: Option<&str>,
        redirect: &str,
    ) -> Result<ConnectorToken, String> {
        let token_url = if kind == "threads" {
            THREADS_TOKEN_URL
        } else {
            FB_TOKEN_URL
        };
        let mut form: Vec<(&str, &str)> = vec![
            ("client_id", cid),
            ("code", code),
            ("redirect_uri", redirect),
        ];
        if kind == "threads" {
            // Threads requires grant_type=authorization_code in the body.
            form.push(("grant_type", "authorization_code"));
        }
        ssrf_check_url(token_url)
            .await
            .map_err(|e| e.to_string())?;
        let mut body = form
            .iter()
            .map(|(k, v)| format!("{}={}", urlencode(k), urlencode(v)))
            .collect::<Vec<_>>()
            .join("&");
        if let Some(s) = secret {
            body.push_str(&format!("&client_secret={}", urlencode(s)));
        }
        let resp = client()
            .post(token_url)
            .timeout(HTTP_TIMEOUT)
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
            return Err(oauth_error(kind, &json));
        }
        let access = json
            .get("access_token")
            .and_then(Value::as_str)
            .ok_or_else(|| "token exchange: response has no access_token".to_string())?
            .to_string();
        let short_expires = json.get("expires_in").and_then(Value::as_i64);

        // Upgrade to a 60-day long-lived token when we have the client
        // secret; otherwise keep the short-lived one honestly.
        let (access, expires_at) = match self
            .upgrade_long_lived(kind, &access, cid, secret)
            .await
        {
            Ok((a, e)) => (a, e),
            Err(_) => (access, short_expires.map(|s| now_secs() + s)),
        };

        // Probe /me so we only store a verified token with a known user id.
        let (user_id, name) = self.probe_identity(kind, &access).await?;
        let provider_label = if kind == "threads" {
            "threads".to_string()
        } else {
            let hint = std::env::var("BOOM_META_PROVIDER")
                .unwrap_or_default()
                .to_ascii_lowercase();
            if hint == "instagram" {
                "instagram".to_string()
            } else {
                "facebook".to_string()
            }
        };
        Ok(ConnectorToken {
            access_token: access,
            refresh_token: None,
            expires_at,
            extra: serde_json::json!({
                "provider": provider_label,
                "user_id": user_id,
                "name": name,
                "client_id": cid,
                "obtained_at": now_secs(),
            }),
        })
    }

    /// Exchange a short-lived token for a 60-day long-lived one.
    /// Returns (access_token, expires_at). Requires the client secret.
    async fn upgrade_long_lived(
        &self,
        kind: &str,
        short: &str,
        cid: &str,
        secret: Option<&str>,
    ) -> Result<(String, Option<i64>), String> {
        let secret =
            secret.ok_or_else(|| "no client secret — skipping long-lived upgrade".to_string())?;
        let url = if kind == "threads" {
            format!(
                "{THREADS_LONG_LIVED_URL}?grant_type=th_exchange_token&client_secret={}&access_token={}",
                urlencode(secret),
                urlencode(short)
            )
        } else {
            format!(
                "{FB_TOKEN_URL}?grant_type=fb_exchange_token&client_id={}&client_secret={}&fb_exchange_token={}",
                urlencode(cid),
                urlencode(secret),
                urlencode(short)
            )
        };
        ssrf_check_url(&url).await.map_err(|e| e.to_string())?;
        let resp = client()
            .get(&url)
            .timeout(HTTP_TIMEOUT)
            .send()
            .await
            .map_err(|e| format!("long-lived exchange failed: {e}"))?;
        let status = resp.status();
        let json: Value = resp
            .json()
            .await
            .map_err(|e| format!("long-lived exchange: bad JSON: {e}"))?;
        if !status.is_success() {
            return Err(oauth_error(kind, &json));
        }
        let access = json
            .get("access_token")
            .and_then(Value::as_str)
            .ok_or_else(|| "long-lived exchange: no access_token".to_string())?
            .to_string();
        let expires_at = json
            .get("expires_in")
            .and_then(Value::as_i64)
            .map(|s| now_secs() + s);
        Ok((access, expires_at))
    }

    /// `GET /me` with the fresh token — proves the token works and learns
    /// the user id + display name. Fails honestly otherwise.
    async fn probe_identity(
        &self,
        kind: &str,
        access: &str,
    ) -> Result<(String, String), String> {
        let (base, fields) = if kind == "threads" {
            (THREADS_GRAPH, "id,username")
        } else {
            (FB_GRAPH, "id,name")
        };
        let url = format!("{base}/me?fields={fields}&access_token={}", urlencode(access));
        ssrf_check_url(&url).await.map_err(|e| e.to_string())?;
        let resp = client()
            .get(&url)
            .timeout(HTTP_TIMEOUT)
            .send()
            .await
            .map_err(|e| format!("identity probe failed: {e}"))?;
        let status = resp.status();
        let json: Value = resp
            .json()
            .await
            .map_err(|e| format!("identity probe: bad JSON: {e}"))?;
        if !status.is_success() {
            return Err(format!(
                "token obtained but the /me probe failed: {}",
                oauth_error(kind, &json)
            ));
        }
        let id = json
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if id.is_empty() {
            return Err(
                "token obtained but /me returned no id — check the token's permissions".to_string(),
            );
        }
        let name = json
            .get("name")
            .or_else(|| json.get("username"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        Ok((id, name))
    }
}

#[async_trait]
impl Connector for SocialConnector {
    fn id(&self) -> &'static str {
        CONNECTOR_ID
    }

    fn name(&self) -> &'static str {
        "Social (Meta)"
    }

    fn description(&self) -> &'static str {
        "Facebook, Instagram and Threads through the Meta Graph API (OAuth2). \
         Connect: create a Meta app (developers.facebook.com, add Facebook Login), save \
         its App ID / App Secret in Settings (or set BOOM_META_CLIENT_ID / \
         BOOM_META_CLIENT_SECRET), then click Connect — the one-click browser flow \
         returns to this server's OAuth callback — or ask a bot for a social_connect_link \
         and authorize on facebook.com; Boom finishes automatically. The manual \
         paste-code flow (connect_url() + exchange_code) remains as a fallback. \
         For Threads, complete the Threads OAuth flow \
         instead and exchange that code — the provider is detected automatically. \
         Tools only ever touch YOUR OWN account and Pages: read your profile, read your \
         own recent posts, publish as you / your Page. They cannot read anyone else's \
         feed. Facebook publishes to one of your Pages (page access token resolved \
         automatically). Instagram needs an image (media_url) and a linked \
         Business/Creator account — text-only Instagram posts are impossible via the API."
    }

    fn auth_kind(&self) -> &'static str {
        "oauth2"
    }

    fn is_connected(&self) -> bool {
        match load_token(CONNECTOR_ID) {
            Some(t) => {
                if t.access_token.trim().is_empty() {
                    return false;
                }
                match t.expires_at {
                    // An expired token is reported as disconnected so the UI
                    // offers reconnect instead of failing calls.
                    Some(exp) => now_secs() < exp - 60,
                    // No expiry info — the API 401 path reports it honestly.
                    None => true,
                }
            }
            _ => std::env::var("BOOM_META_ACCESS_TOKEN")
                .map(|v| !v.trim().is_empty())
                .unwrap_or(false),
        }
    }

    fn connect_url(&self) -> Result<String, String> {
        let cid = client_id().ok_or_else(meta_app_not_configured)?;
        Ok(build_connect_url(&cid, &redirect_uri(), None))
    }

    /// One-click flow: the consent URL must carry THIS server's callback
    /// as its redirect (byte-identical to the one the callback route
    /// later presents at exchange) plus the server-minted `state`. The
    /// trait default would append `state` to the manual-paste URL, whose
    /// redirect points at facebook.com — Facebook would send the code
    /// there instead of back to Boom.
    fn oauth_authorize_url(&self, redirect_uri: &str, state: &str) -> Result<String, String> {
        let cid = client_id().ok_or_else(meta_app_not_configured)?;
        Ok(build_connect_url(&cid, redirect_uri, Some(state)))
    }

    async fn exchange_code(&mut self, code: &str) -> Result<(), String> {
        self.exchange_code_at(code, &redirect_uri()).await
    }

    /// One-click counterpart of [`Connector::exchange_code`]: the code
    /// was issued for the server callback URI, so the token exchange
    /// must present that exact redirect (Meta rejects a mismatch).
    async fn exchange_code_with_redirect(
        &mut self,
        code: &str,
        redirect_uri: &str,
    ) -> Result<(), String> {
        self.exchange_code_at(code, redirect_uri).await
    }

    fn disconnect(&mut self) -> Result<(), String> {
        delete_token(CONNECTOR_ID).map_err(|e| format!("failed deleting social token: {e}"))?;
        Ok(())
    }

    fn register_tools(&self, reg: &mut crate::tools::ToolRegistry) {
        reg.register("social", SocialConnectLink);
        reg.register("social", SocialProfile);
        reg.register("social", SocialRead);
        reg.register("social", SocialPost);
    }
}

// ---------------------------------------------------------------------------
// social_profile
// ---------------------------------------------------------------------------

pub struct SocialProfile;

#[async_trait]
impl Tool for SocialProfile {
    fn name(&self) -> &str {
        "social_profile"
    }
    fn description(&self) -> &str {
        "Read YOUR OWN Facebook/Instagram/Threads profile This only ever returns YOUR data, never other people's.  (id, name/username). \
         provider: \"facebook\" | \"instagram\" | \"threads\". \
         Only your own account — this tool cannot look up anyone else."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[(
                "provider",
                "string",
                "Which network: \"facebook\", \"instagram\" or \"threads\"",
            )],
            &["provider"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let provider = SocialProvider::from_str(&req_str(&args, "provider")?)?;
        let tok = stored_token()?;
        let (id, name) = match provider {
            SocialProvider::Facebook => {
                let v = graph_get(FB_GRAPH, "/me", &[("fields", "id,name")], &tok.access_token).await?;
                parse_profile(provider, &v)?
            }
            SocialProvider::Instagram => {
                let ig = resolve_ig_user_id(&tok, None).await?;
                let v = graph_get(
                    FB_GRAPH,
                    &format!("/{ig}"),
                    &[("fields", "id,username,name")],
                    &tok.access_token,
                )
                .await?;
                parse_profile(provider, &v)?
            }
            SocialProvider::Threads => {
                let v = graph_get(
                    THREADS_GRAPH,
                    "/me",
                    &[("fields", "id,username")],
                    &tok.access_token,
                )
                .await?;
                parse_profile(provider, &v)?
            }
        };
        Ok(serde_json::json!({"provider": provider.as_str(), "id": id, "name": name}))
    }
}

// ---------------------------------------------------------------------------
// social_read
// ---------------------------------------------------------------------------

pub struct SocialRead;

#[async_trait]
impl Tool for SocialRead {
    fn name(&self) -> &str {
        "social_read"
    }
    fn description(&self) -> &str {
        "Read YOUR OWN recent posts Only your own content is accessible.  (your profile or your Facebook Page). \
         provider: \"facebook\" | \"instagram\" | \"threads\"; limit 1-25 (default 5). \
         Only your own content — other people's feeds are not accessible."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                (
                    "provider",
                    "string",
                    "Which network: \"facebook\", \"instagram\" or \"threads\"",
                ),
                (
                    "limit",
                    "integer",
                    "How many recent posts to return (1-25, default 5)",
                ),
            ],
            &["provider"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let provider = SocialProvider::from_str(&req_str(&args, "provider")?)?;
        let limit = normalize_limit(opt_u64(&args, "limit", 5));
        let tok = stored_token()?;
        let limit_s = limit.to_string();
        let posts = match provider {
            SocialProvider::Facebook => {
                let path = match facebook_read_target(&tok).await? {
                    FacebookReadTarget::Page(pid) => format!("/{pid}/posts"),
                    FacebookReadTarget::Me => {
                        let uid = token_user_id(&tok).unwrap_or_else(|_| "me".to_string());
                        format!("/{uid}/posts")
                    }
                };
                let v = graph_get(
                    FB_GRAPH,
                    &path,
                    &[
                        ("fields", "id,message,created_time,permalink_url"),
                        ("limit", limit_s.as_str()),
                    ],
                    &tok.access_token,
                )
                .await?;
                parse_post_list(provider, &v)?
            }
            SocialProvider::Instagram => {
                let ig = resolve_ig_user_id(&tok, None).await?;
                let v = graph_get(
                    FB_GRAPH,
                    &format!("/{ig}/media"),
                    &[
                        ("fields", "id,caption,media_type,timestamp,permalink"),
                        ("limit", limit_s.as_str()),
                    ],
                    &tok.access_token,
                )
                .await?;
                parse_post_list(provider, &v)?
            }
            SocialProvider::Threads => {
                let v = graph_get(
                    THREADS_GRAPH,
                    "/me/threads",
                    &[("fields", "id,text,timestamp,permalink"), ("limit", limit_s.as_str())],
                    &tok.access_token,
                )
                .await?;
                parse_post_list(provider, &v)?
            }
        };
        Ok(serde_json::json!({
            "provider": provider.as_str(),
            "count": posts.len(),
            "items": posts.iter().map(|p| serde_json::json!({
                "id": p.id,
                "text": p.text,
                "created": p.created,
                "permalink": p.permalink,
            })).collect::<Vec<_>>(),
        }))
    }
}

// ---------------------------------------------------------------------------
// social_post
// ---------------------------------------------------------------------------

pub struct SocialPost;

#[async_trait]
impl Tool for SocialPost {
    fn name(&self) -> &str {
        "social_post"
    }
    fn description(&self) -> &str {
        "Publish a post as yourself / your Page. Publish a post as yourself or your Page. `provider`: `facebook` | `instagram` | `threads`; `text` is required. Use only when the user explicitly asked to post AND approved the exact text. Posting is public and irreversible -- never post speculatively.  provider: \"facebook\" | \"instagram\" | \"threads\"; \
         text is required. Facebook posts to one of YOUR Pages (pass \"page_id\", or it is \
         auto-detected when you manage exactly one Page — the Page access token is resolved \
         automatically). Instagram REQUIRES \"media_url\" (the API has no text-only posts; your \
         text becomes the caption) and a linked Instagram Business/Creator account (or \
         \"ig_user_id\"). Threads publishes text posts (max 500 characters). Nothing is posted \
         without this tool being called."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                (
                    "provider",
                    "string",
                    "Which network: \"facebook\", \"instagram\" or \"threads\"",
                ),
                (
                    "text",
                    "string",
                    "Post text (used as the caption on Instagram)",
                ),
                (
                    "page_id",
                    "string",
                    "Facebook Page to post as (optional; auto-detected when you manage exactly one Page)",
                ),
                (
                    "ig_user_id",
                    "string",
                    "Instagram Business/Creator account id (optional; auto-detected from your linked Pages)",
                ),
                (
                    "media_url",
                    "string",
                    "Public image URL — REQUIRED for Instagram (text-only posts are not supported by the Instagram API)",
                ),
            ],
            &["provider", "text"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let provider = SocialProvider::from_str(&req_str(&args, "provider")?)?;
        let text = req_str(&args, "text")?;
        if text.trim().is_empty() {
            return Err(ToolError::InvalidArgs("text must not be empty".into()));
        }
        // Provider-specific arg validation BEFORE any token use, so bad args
        // fail fast and offline.
        let media_url: Option<String> = match provider {
            SocialProvider::Instagram => Some(
                args.get("media_url")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(|| {
                        ToolError::InvalidArgs(
                            "Instagram requires \"media_url\" — the Instagram API does not support \
                             text-only posts; your text is used as the caption"
                                .to_string(),
                        )
                    })?
                    .to_string(),
            ),
            _ => args
                .get("media_url")
                .and_then(Value::as_str)
                .map(str::to_string),
        };
        if provider == SocialProvider::Threads && text.chars().count() > THREADS_MAX_CHARS {
            return Err(ToolError::InvalidArgs(format!(
                "Threads posts are limited to {THREADS_MAX_CHARS} characters (got {})",
                text.chars().count()
            )));
        }
        let tok = stored_token()?;
        match provider {
            SocialProvider::Facebook => {
                let (page_id, page_token) =
                    resolve_page_for_post(&tok, args.get("page_id").and_then(Value::as_str)).await?;
                let v = graph_post(
                    FB_GRAPH,
                    &format!("/{page_id}/feed"),
                    &[("message", text.as_str())],
                    &page_token,
                )
                .await?;
                let id = v
                    .get("id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| ToolError::Http("post response has no 'id'".to_string()))?;
                Ok(serde_json::json!({"provider": "facebook", "page_id": page_id, "id": id}))
            }
            SocialProvider::Instagram => {
                let media_url = media_url.expect("validated above");
                let ig = resolve_ig_user_id(&tok, args.get("ig_user_id").and_then(Value::as_str)).await?;
                // Step 1: create the media container.
                let c = graph_post(
                    FB_GRAPH,
                    &format!("/{ig}/media"),
                    &[("image_url", media_url.as_str()), ("caption", text.as_str())],
                    &tok.access_token,
                )
                .await?;
                let container = c
                    .get("id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        ToolError::Http("media container response has no 'id'".to_string())
                    })?;
                // Step 2: publish the container.
                let p = graph_post(
                    FB_GRAPH,
                    &format!("/{ig}/media_publish"),
                    &[("creation_id", container)],
                    &tok.access_token,
                )
                .await?;
                let id = p
                    .get("id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| ToolError::Http("publish response has no 'id'".to_string()))?;
                Ok(serde_json::json!({
                    "provider": "instagram",
                    "ig_user_id": ig,
                    "container_id": container,
                    "id": id,
                }))
            }
            SocialProvider::Threads => {
                // Step 1: create the text container.
                let c = graph_post(
                    THREADS_GRAPH,
                    "/me/threads",
                    &[("media_type", "TEXT"), ("text", text.as_str())],
                    &tok.access_token,
                )
                .await?;
                let container = c
                    .get("id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        ToolError::Http("threads container response has no 'id'".to_string())
                    })?;
                // Step 2: publish it.
                let p = graph_post(
                    THREADS_GRAPH,
                    "/me/threads_publish",
                    &[("creation_id", container)],
                    &tok.access_token,
                )
                .await?;
                let id = p
                    .get("id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        ToolError::Http("threads publish response has no 'id'".to_string())
                    })?;
                Ok(serde_json::json!({
                    "provider": "threads",
                    "container_id": container,
                    "id": id,
                }))
            }
        }
    }
}

// ---------------------------------------------------------------------------
// social_connect_link
// ---------------------------------------------------------------------------

/// Mint the one-click Meta authorization link for the user (Son's flow:
/// the bot generates the link, the user approves on facebook.com, and
/// Boom's own OAuth callback receives the result — no code pasting).
pub struct SocialConnectLink;

#[async_trait]
impl Tool for SocialConnectLink {
    fn name(&self) -> &str {
        "social_connect_link"
    }
    fn description(&self) -> &str {
        "Generate a one-time Facebook/Instagram authorization link to connect Social (Meta) \
         to Boom. Send the returned auth_url (or suggested_message) to the user: they approve \
         on facebook.com and Boom's callback finishes the connection automatically — no codes \
         to copy. The link requests ONLY pages_read_engagement, pages_manage_posts, \
         instagram_basic and instagram_content_publish for the user's OWN Pages/account, \
         expires in 10 minutes, and can be revoked anytime in Facebook settings. \
         If Social is already connected, reports who is connected instead of minting a link."
    }
    fn schema(&self) -> Value {
        schema_of(&[], &[])
    }
    async fn execute(&self, _args: Value) -> Result<Value, ToolError> {
        let connector = SocialConnector::new();
        if connector.is_connected() {
            let tok = stored_token()?;
            let name = tok
                .extra
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let provider = tok
                .extra
                .get("provider")
                .and_then(Value::as_str)
                .unwrap_or("facebook")
                .to_string();
            return Ok(serde_json::json!({
                "connected": true,
                "provider": provider,
                "name": name,
            }));
        }
        // The callback must land on the running Boom server — without a
        // bound port in this process there is nothing to redirect to,
        // so decline honestly instead of minting a dead link.
        let port = crate::connectors::bound_api_port().ok_or_else(|| {
            ToolError::Other(
                "the Boom server is not running in this process, so it cannot receive the \
                 Facebook callback — connect Social (Meta) from Settings → Plugins in the \
                 Boom app instead"
                    .to_string(),
            )
        })?;
        let redirect = format!("http://127.0.0.1:{port}/api/connectors/social/oauth/callback");
        let state = crate::server::oauth_state::mint(CONNECTOR_ID).map_err(ToolError::Other)?;
        let url = connector
            .oauth_authorize_url(&redirect, &state)
            .map_err(ToolError::Other)?;
        Ok(serde_json::json!({
            "connected": false,
            "auth_url": url,
            "expires_in_secs": 600,
            "suggested_message": format!(
                "Sếp bấm vào đây để cấp quyền cho Boom kết nối Facebook/Instagram: {url}\n\
                 (Link dùng một lần, hết hạn sau 10 phút. Boom chỉ xin quyền đọc và đăng bài \
                 trên Page của sếp, thu hồi lúc nào cũng được trong Cài đặt Facebook → \
                 Ứng dụng và trang web.)"
            ),
        }))
    }
}

// ---------------------------------------------------------------------------
// Tests (offline — no network; pure parsers, arg validation, honest degrade)
// ---------------------------------------------------------------------------


#[cfg(test)]
#[path = "social_tests.rs"]
mod tests;
