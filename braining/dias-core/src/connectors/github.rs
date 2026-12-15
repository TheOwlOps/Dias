//! GitHub connector — list repositories, read issues, and search the GitHub REST API.
//!
//! Auth is a personal access token (PAT): [`GitHubConnector::exchange_code`]
//! treats its `code` argument as the PAT, verifies it with `GET /user`, and
//! stores it in `$DIAS_HOME/connectors/github.json` (mode 0600) as
//! `access_token`, together with `extra.login`. Every tool call loads the
//! token fresh from that file, so the connector struct itself holds no
//! secret — `Debug` output and error messages can never leak it.
//!
//! Rate limits are handled honestly: a 403 with `x-ratelimit-remaining: 0`
//! surfaces a clear "GitHub rate limit exceeded" message instead of a
//! generic failure.
//!
//! ## Merge note for the coordinator
//!
//! Drop this file at `braining/dias-core/src/connectors/github.rs` and declare
//! `pub mod github;` in `src/connectors/mod.rs`. Everything it needs (the
//! `Connector` trait, the token helpers) is defined in the "Shared connector
//! contract" section below so it compiles standalone inside `dias-core`
//! without touching existing files. If a shared `Connector` trait / token
//! helpers have already landed in a parent module, delete that section and
//! `use super::{Connector, delete_token, load_token, save_token};` instead —
//! the shapes are identical, except this file's token document carries the
//! PAT under `access_token` (per the connector contract) plus an `extra` map.

use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;

use crate::tools::{opt_str, opt_u64, req_str, schema_of, Tool, ToolError, ToolRegistry};
use super::Connector;


// ---------------------------------------------------------------------------
// Token persistence helpers
// ---------------------------------------------------------------------------
//
// Contract: tokens live in `$DIAS_HOME/connectors/<id>.json` written with
// mode 0600. `$DIAS_HOME` defaults to `~/.dias`.

fn dias_home() -> PathBuf {
    if let Ok(dir) = std::env::var("DIAS_HOME") {
        let dir = dir.trim();
        if !dir.is_empty() {
            return PathBuf::from(dir);
        }
    }
    dirs::home_dir()
        .map(|h| h.join(".dias"))
        .unwrap_or_else(|| PathBuf::from(".dias"))
}

fn token_path(id: &str) -> PathBuf {
    dias_home().join("connectors").join(format!("{id}.json"))
}

/// Read the token document, degrading to an empty object on any problem.
fn read_doc(id: &str) -> Value {
    std::fs::read_to_string(token_path(id))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .filter(|v| v.is_object())
        .unwrap_or_else(|| serde_json::json!({}))
}

/// Atomic 0600 write of the token document.
fn write_doc(id: &str, doc: &Value) -> Result<(), String> {
    let path = token_path(id);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create connector dir: {e}"))?;
    }
    let body = serde_json::to_string_pretty(doc)
        .map_err(|e| format!("cannot serialize token file: {e}"))?;
    // Write temp + chmod 0600 + rename, mirroring
    // `server::state::atomic_write_secret`.
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, body.as_bytes()).map_err(|e| format!("cannot write token file: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("cannot chmod token file: {e}"))?;
    }
    std::fs::rename(&tmp, &path).map_err(|e| format!("cannot write token file: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("cannot chmod token file: {e}"))?;
    }
    Ok(())
}

/// Load the stored token for connector `id`. Returns `None` when the file is
/// absent or unreadable — never an error. Reads `access_token` (the contract
/// field), falling back to `token` for older documents.
pub fn load_token(id: &str) -> Option<String> {
    let doc = read_doc(id);
    doc.get("access_token")
        .or_else(|| doc.get("token"))
        .and_then(Value::as_str)
        .filter(|t| !t.trim().is_empty())
        .map(str::to_string)
}

/// Persist the token for connector `id` (file mode 0600). Existing `extra`
/// fields are preserved.
pub fn save_token(id: &str, token: &str) -> Result<(), String> {
    let mut doc = read_doc(id);
    doc["id"] = Value::String(id.to_string());
    doc["access_token"] = Value::String(token.to_string());
    // Drop any legacy `token` field so there is a single source of truth.
    if let Some(obj) = doc.as_object_mut() {
        obj.remove("token");
    }
    write_doc(id, &doc)
}

/// Store one `extra` field (e.g. the verified GitHub login) without
/// disturbing the saved token.
pub fn save_extra(id: &str, key: &str, value: &str) -> Result<(), String> {
    let mut doc = read_doc(id);
    let mut extra = doc
        .get("extra")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    extra.insert(key.to_string(), Value::String(value.to_string()));
    doc["extra"] = Value::Object(extra);
    write_doc(id, &doc)
}

/// Read one `extra` field back.
pub fn load_extra(id: &str, key: &str) -> Option<String> {
    read_doc(id)
        .get("extra")
        .and_then(|e| e.get(key))
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// Delete the stored token for connector `id`. Missing file is fine.
pub fn delete_token(id: &str) -> Result<(), String> {
    match std::fs::remove_file(token_path(id)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("cannot delete token file: {e}")),
    }
}

// ---------------------------------------------------------------------------
// GitHub connector
// ---------------------------------------------------------------------------

const CONNECTOR_ID: &str = "github";
const API_BASE: &str = "https://api.github.com";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

const CONNECT_INSTRUCTIONS: &str = "GitHub uses a personal access token — POST it to /api/connectors/github/token.\n\
Create one at https://github.com/settings/tokens : Settings → Developer settings → \
Personal access tokens → Tokens (classic) → Generate new token (classic). \
Required scopes: `repo` (to list private repositories) and `read:user` (to verify the token). \
The token is verified with GET /user and stored in $DIAS_HOME/connectors/github.json (mode 0600).";

/// GitHub REST API connector. Holds no secret: the PAT is loaded from the
/// token file on every call, so `exchange_code`/`disconnect` take effect
/// immediately for all registered tools.
pub struct GitHubConnector {
    api_base: String,
}

impl GitHubConnector {
    /// Production constructor: real GitHub API, token from `$DIAS_HOME`.
    pub fn new() -> Self {
        Self::with_api_base(API_BASE)
    }

    /// Constructor with an explicit API base — tests drive a local mock
    /// server through this.
    pub fn with_api_base(api_base: impl Into<String>) -> Self {
        Self {
            api_base: api_base.into(),
        }
    }

    fn api_base(&self) -> &str {
        &self.api_base
    }
}

impl Default for GitHubConnector {
    fn default() -> Self {
        Self::new()
    }
}

/// Never print the token in logs or Debug output — the struct holds no
/// token at all, and this impl makes that a compile-time guarantee.
impl fmt::Debug for GitHubConnector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GitHubConnector")
            .field("api_base", &self.api_base)
            .field("connected", &self.is_connected())
            .field("access_token", &"<redacted>")
            .finish()
    }
}

#[async_trait]
impl Connector for GitHubConnector {
    fn id(&self) -> &'static str {
        CONNECTOR_ID
    }
    fn name(&self) -> &'static str {
        "GitHub"
    }
    fn description(&self) -> &'static str {
        "GitHub REST API: list your repositories, read issues, and search \
         repositories, issues and code. Authenticates with a personal access token."
    }
    fn auth_kind(&self) -> &'static str {
        "api_key"
    }
    fn connect_url(&self) -> Result<String, String> {
        // No OAuth: the "code" step consumes the raw PAT instead.
        Err(CONNECT_INSTRUCTIONS.to_string())
    }
    async fn exchange_code(&mut self, code: &str) -> Result<(), String> {
        let pat = code.trim();
        if pat.is_empty() {
            return Err("empty personal access token".to_string());
        }
        let login = verify_pat(self.api_base(), pat).await?;
        save_token(CONNECTOR_ID, pat)?;
        save_extra(CONNECTOR_ID, "login", &login)?;
        Ok(())
    }
    fn disconnect(&mut self) -> Result<(), String> {
        delete_token(CONNECTOR_ID)
    }
    fn register_tools(&self, reg: &mut ToolRegistry) {
        reg.register("github", ReposTool::new(self.api_base.clone()));
        reg.register("github", IssuesTool::new(self.api_base.clone()));
        reg.register("github", SearchTool::new(self.api_base.clone()));
    }
}

// ---------------------------------------------------------------------------
// HTTP transport
// ---------------------------------------------------------------------------

/// Outcome of one GitHub API call, with the rate-limit header we care about.
struct GhResponse {
    status: u16,
    rate_remaining: Option<u64>,
    body: Value,
}

fn http_client() -> Result<reqwest::Client, ToolError> {
    reqwest::Client::builder()
        .timeout(REQUEST_TIMEOUT)
        .user_agent("dias")
        .build()
        .map_err(|e| ToolError::Http(format!("failed to build HTTP client: {e}")))
}

/// GET against the GitHub API with the standard headers
/// (`Authorization: Bearer <PAT>`, `Accept: application/vnd.github+json`,
/// `X-GitHub-Api-Version: 2022-11-28`). The token travels only in the
/// Authorization header and is never logged.
async fn gh_get(
    api_base: &str,
    token: &str,
    path: &str,
    query: &[(&str, String)],
) -> Result<GhResponse, ToolError> {
    let url = format!("{}{}", api_base.trim_end_matches('/'), path);
    let resp = http_client()?
        .get(&url)
        .bearer_auth(token)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .query(&query)
        .send()
        .await
        .map_err(transport_error)?;
    let status = resp.status().as_u16();
    let rate_remaining = resp
        .headers()
        .get("x-ratelimit-remaining")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok());
    let text = resp
        .text()
        .await
        .map_err(|_| ToolError::Http("failed to read GitHub response body".to_string()))?;
    let body = serde_json::from_str::<Value>(text.trim()).unwrap_or(Value::Null);
    Ok(GhResponse {
        status,
        rate_remaining,
        body,
    })
}

/// Generic transport failure message. Deliberately generic: reqwest errors
/// can echo request details, and we never want the token in an error.
fn transport_error(err: reqwest::Error) -> ToolError {
    if err.is_timeout() {
        ToolError::Timeout(30)
    } else if err.is_connect() {
        ToolError::Http("could not reach the GitHub API (connection failed)".to_string())
    } else {
        ToolError::Http("GitHub request failed".to_string())
    }
}

/// Short `message` from a GitHub error body (`{"message": "..."}`).
fn api_message(body: &Value) -> &str {
    body.get("message")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
}

/// Map a non-2xx GitHub response to a `ToolError`. A 403 with
/// `x-ratelimit-remaining: 0` gets an explicit rate-limit message; nothing
/// here ever contains the token.
fn check_status(resp: &GhResponse) -> Result<(), ToolError> {
    if (200..300).contains(&resp.status) {
        return Ok(());
    }
    let msg = api_message(&resp.body);
    let detail = if msg.is_empty() {
        "no detail from GitHub".to_string()
    } else {
        msg.to_string()
    };
    match resp.status {
        401 => Err(ToolError::Other(
            "GitHub rejected the token (401 Unauthorized): it is invalid, expired or revoked — \
             reconnect with a fresh personal access token"
                .to_string(),
        )),
        403 if resp.rate_remaining == Some(0) || msg.to_lowercase().contains("rate limit") => {
            Err(ToolError::Other(
                "GitHub rate limit exceeded (x-ratelimit-remaining=0): wait for the rate-limit \
                 window to reset before retrying"
                    .to_string(),
            ))
        }
        403 => Err(ToolError::Other(format!(
            "GitHub refused the request (403 Forbidden): {detail}"
        ))),
        404 => Err(ToolError::NotFound(format!(
            "GitHub resource not found (404): {detail}"
        ))),
        s => Err(ToolError::Http(format!("GitHub returned HTTP {s}: {detail}"))),
    }
}

/// Load the PAT or fail honestly when the connector was never connected.
fn require_token() -> Result<String, ToolError> {
    load_token(CONNECTOR_ID).ok_or_else(|| {
        ToolError::Other(
            "GitHub is not connected: no personal access token is stored. Paste a token via \
             the token endpoint first (see the connector's connect instructions)."
                .to_string(),
        )
    })
}

/// Verify a candidate PAT with `GET /user`. Returns the account login on
/// success. Error messages never contain the token.
async fn verify_pat(api_base: &str, pat: &str) -> Result<String, String> {
    let resp = gh_get(api_base, pat, "/user", &[]).await.map_err(|e| match e {
        ToolError::Timeout(_) => "connection to GitHub timed out".to_string(),
        _ => "could not reach the GitHub API".to_string(),
    })?;
    match resp.status {
        200 => resp
            .body
            .get("login")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| "GitHub /user response did not contain a login".to_string()),
        401 => Err("GitHub rejected the personal access token (401 Unauthorized): it is invalid \
                    or revoked — the token was NOT saved"
            .to_string()),
        403 if resp.rate_remaining == Some(0) => Err(
            "GitHub rate limit exceeded (x-ratelimit-remaining=0): try again later".to_string(),
        ),
        s => Err(format!(
            "GitHub token verification failed (HTTP {s}): the token was NOT saved"
        )),
    }
}

// ---------------------------------------------------------------------------
// Argument validation
// ---------------------------------------------------------------------------

/// Validate a string arg against an allow-list (case-insensitive).
fn validate_enum(raw: &str, allowed: &[&str], arg: &str) -> Result<String, ToolError> {
    let v = raw.trim().to_lowercase();
    if allowed.contains(&v.as_str()) {
        Ok(v)
    } else {
        Err(ToolError::InvalidArgs(format!(
            "invalid {arg} '{raw}': expected one of {}",
            allowed.join(", ")
        )))
    }
}

/// Validate a GitHub owner/repo path segment: non-empty, safe charset only
/// (prevents path injection into the request URL).
fn validate_name(raw: &str, arg: &str) -> Result<String, ToolError> {
    let v = raw.trim();
    if v.is_empty() {
        return Err(ToolError::InvalidArgs(format!(
            "missing required argument '{arg}'"
        )));
    }
    if v.chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
    {
        Ok(v.to_string())
    } else {
        Err(ToolError::InvalidArgs(format!(
            "invalid {arg} '{raw}': only letters, digits, '-', '_' and '.' are allowed"
        )))
    }
}

// ---------------------------------------------------------------------------
// Response summarizers (pure — unit-tested against fixtures)
// ---------------------------------------------------------------------------

fn str_field(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// `{full_name, description, private, html_url, updated_at}`.
fn summarize_repo(v: &Value) -> Value {
    serde_json::json!({
        "full_name": str_field(v, "full_name"),
        "description": v.get("description").and_then(Value::as_str),
        "private": v.get("private").and_then(Value::as_bool).unwrap_or(false),
        "html_url": str_field(v, "html_url"),
        "updated_at": str_field(v, "updated_at"),
    })
}

/// `{number, title, state, html_url, user_login, labels[]}`.
fn summarize_issue(v: &Value) -> Value {
    let labels: Vec<String> = v
        .get("labels")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|l| l.get("name").and_then(Value::as_str).map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    serde_json::json!({
        "number": v.get("number").and_then(Value::as_u64).unwrap_or(0),
        "title": str_field(v, "title"),
        "state": str_field(v, "state"),
        "html_url": str_field(v, "html_url"),
        "user_login": v.get("user").and_then(|u| u.get("login")).and_then(Value::as_str).unwrap_or(""),
        "labels": labels,
    })
}

/// Everything after `/repos/` in a GitHub API URL: `owner/repo`.
fn repo_from_api_url(url: &str) -> String {
    url.split("/repos/").nth(1).unwrap_or("").to_string()
}

/// Per-kind search item summaries.
fn summarize_search_item(kind: &str, v: &Value) -> Value {
    match kind {
        "issues" => serde_json::json!({
            "number": v.get("number").and_then(Value::as_u64).unwrap_or(0),
            "title": str_field(v, "title"),
            "state": str_field(v, "state"),
            "html_url": str_field(v, "html_url"),
            "repository": repo_from_api_url(&str_field(v, "repository_url")),
        }),
        "code" => serde_json::json!({
            "name": str_field(v, "name"),
            "path": str_field(v, "path"),
            "html_url": str_field(v, "html_url"),
            "repository": v.get("repository").map(|r| str_field(r, "full_name")).unwrap_or_default(),
        }),
        _ => serde_json::json!({
            "full_name": str_field(v, "full_name"),
            "description": v.get("description").and_then(Value::as_str),
            "html_url": str_field(v, "html_url"),
            "stargazers_count": v.get("stargazers_count").and_then(Value::as_u64).unwrap_or(0),
            "language": v.get("language").and_then(Value::as_str),
        }),
    }
}

// ---------------------------------------------------------------------------
// Tools
// ---------------------------------------------------------------------------

/// `github_repos` — `GET /user/repos`.
pub struct ReposTool {
    api_base: String,
}

impl ReposTool {
    pub fn new(api_base: String) -> Self {
        Self { api_base }
    }
}

#[async_trait]
impl Tool for ReposTool {
    fn name(&self) -> &str {
        "github_repos"
    }
    fn description(&self) -> &str {
        "List the authenticated user's GitHub repositories (full_name, description, \
         visibility, URL, last update)."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                (
                    "visibility",
                    "string",
                    "Filter repositories: all, public, or private (default all)",
                ),
                (
                    "per_page",
                    "integer",
                    "Results per page, max 100 (default 30)",
                ),
                (
                    "sort",
                    "string",
                    "Sort by: created, updated, pushed, or full_name (default full_name)",
                ),
            ],
            &[],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let token = require_token()?;
        let visibility = validate_enum(
            opt_str(&args, "visibility", "all"),
            &["all", "public", "private"],
            "visibility",
        )?;
        let per_page = opt_u64(&args, "per_page", 30).clamp(1, 100);
        let sort = validate_enum(
            opt_str(&args, "sort", "full_name"),
            &["created", "updated", "pushed", "full_name"],
            "sort",
        )?;
        let resp = gh_get(
            &self.api_base,
            &token,
            "/user/repos",
            &[
                ("visibility", visibility),
                ("per_page", per_page.to_string()),
                ("sort", sort),
            ],
        )
        .await?;
        check_status(&resp)?;
        let repos: Vec<Value> = resp
            .body
            .as_array()
            .map(|a| a.iter().map(summarize_repo).collect())
            .unwrap_or_default();
        Ok(serde_json::json!({ "repos": repos, "count": repos.len() }))
    }
}

/// `github_issues` — `GET /repos/{owner}/{repo}/issues`.
pub struct IssuesTool {
    api_base: String,
}

impl IssuesTool {
    pub fn new(api_base: String) -> Self {
        Self { api_base }
    }
}

#[async_trait]
impl Tool for IssuesTool {
    fn name(&self) -> &str {
        "github_issues"
    }
    fn description(&self) -> &str {
        "List issues of a GitHub repository (number, title, state, URL, author, labels)."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("owner", "string", "Repository owner (user or org)"),
                ("repo", "string", "Repository name"),
                (
                    "state",
                    "string",
                    "Issue state: open, closed, or all (default open)",
                ),
                (
                    "per_page",
                    "integer",
                    "Results per page, max 100 (default 30)",
                ),
            ],
            &["owner", "repo"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let token = require_token()?;
        let owner = validate_name(&req_str(&args, "owner")?, "owner")?;
        let repo = validate_name(&req_str(&args, "repo")?, "repo")?;
        let state = validate_enum(opt_str(&args, "state", "open"), &["open", "closed", "all"], "state")?;
        let per_page = opt_u64(&args, "per_page", 30).clamp(1, 100);
        let resp = gh_get(
            &self.api_base,
            &token,
            &format!("/repos/{owner}/{repo}/issues"),
            &[("state", state), ("per_page", per_page.to_string())],
        )
        .await?;
        check_status(&resp)?;
        let issues: Vec<Value> = resp
            .body
            .as_array()
            .map(|a| a.iter().map(summarize_issue).collect())
            .unwrap_or_default();
        Ok(serde_json::json!({
            "repository": format!("{owner}/{repo}"),
            "issues": issues,
            "count": issues.len(),
        }))
    }
}

/// `github_search` — `GET /search/{repositories,issues,code}`.
pub struct SearchTool {
    api_base: String,
}

impl SearchTool {
    pub fn new(api_base: String) -> Self {
        Self { api_base }
    }
}

#[async_trait]
impl Tool for SearchTool {
    fn name(&self) -> &str {
        "github_search"
    }
    fn description(&self) -> &str {
        "Search GitHub repositories, issues, or code. For a known repo's issues use `github_issues`; for the user's own repos use `github_repos`.  Returns total_count plus \
         a short summary per hit."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                (
                    "query",
                    "string",
                    "GitHub search query (same syntax as github.com/search)",
                ),
                (
                    "kind",
                    "string",
                    "What to search: repositories, issues, or code (default repositories)",
                ),
                (
                    "per_page",
                    "integer",
                    "Results per page, max 50 (default 10)",
                ),
            ],
            &["query"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let token = require_token()?;
        let query = req_str(&args, "query")?;
        if query.trim().is_empty() {
            return Err(ToolError::InvalidArgs(
                "query must not be empty".to_string(),
            ));
        }
        let kind = validate_enum(
            opt_str(&args, "kind", "repositories"),
            &["repositories", "issues", "code"],
            "kind",
        )?;
        let per_page = opt_u64(&args, "per_page", 10).clamp(1, 50);
        let resp = gh_get(
            &self.api_base,
            &token,
            &format!("/search/{kind}"),
            &[("q", query), ("per_page", per_page.to_string())],
        )
        .await?;
        check_status(&resp)?;
        let items: Vec<Value> = resp
            .body
            .get("items")
            .and_then(Value::as_array)
            .map(|a| a.iter().map(|v| summarize_search_item(&kind, v)).collect())
            .unwrap_or_default();
        Ok(serde_json::json!({
            "kind": kind,
            "total_count": resp.body.get("total_count").and_then(Value::as_u64).unwrap_or(0),
            "items": items,
        }))
    }
}

// ---------------------------------------------------------------------------
// Tests (all offline — fixtures + validation + honest degradation + mock API)
// ---------------------------------------------------------------------------


#[cfg(test)]
#[path = "github_tests.rs"]
mod tests;
