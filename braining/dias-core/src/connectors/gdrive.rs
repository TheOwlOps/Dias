//! Google Drive connector for Dias.
//!
//! Drop-in target: `braining/dias-core/src/connectors/gdrive.rs`.
//!
//! Implements the shared [`Connector`] contract (`super::Connector`, defined
//! by the connectors framework in `braining/dias-core/src/connectors/mod.rs`):
//! OAuth2 connect flow, token persistence under
//! `$DIAS_HOME/connectors/gdrive.json` (0600), automatic access-token refresh,
//! and three tools: `gdrive_list`, `gdrive_download`, `gdrive_upload`.
//!
//! Security notes:
//! * Tokens are never logged. `Debug` impls redact all secrets.
//! * Download `dest_path` (and upload source paths) must resolve — via
//!   `canonicalize` — inside `$DIAS_HOME` or a directory listed in
//!   `DIAS_GDRIVE_ALLOWED_DIRS` (colon-separated). Anything else is refused.
//! * Downloads are capped at 25 MiB; inline (base64) downloads at 5 MiB;
//!   uploads are capped at 25 MiB. Caps are enforced both from the
//!   `Content-Length` header and while streaming, so a lying server cannot
//!   blow memory.
//! * Requests carry a Bearer token over HTTPS only, with bounded timeouts
//!   (30 s list / 60 s download+upload).

use std::env;
use std::fs::OpenOptions;
use std::path::{Component, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::AsyncWriteExt;

use super::{load_oauth_client, Connector};
use crate::tools::{opt_u64, req_str, schema_of, Tool, ToolError, ToolRegistry};

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

/// Connector id used for the token file name (`gdrive.json`).
pub const CONNECTOR_ID: &str = "gdrive";

const AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const DRIVE_API: &str = "https://www.googleapis.com/drive/v3";
const UPLOAD_API: &str = "https://www.googleapis.com/upload/drive/v3";

const SCOPES: &str = "https://www.googleapis.com/auth/drive.readonly \
                      https://www.googleapis.com/auth/drive.file";

/// Localhost callback the OAuth client must have registered. Overridable via
/// `DIAS_GOOGLE_REDIRECT_URI` when the registered URI differs.
const DEFAULT_REDIRECT_URI: &str = "http://127.0.0.1:18793/oauth/callback";

/// Max bytes accepted for a file download (25 MiB).
pub const MAX_DOWNLOAD_BYTES: u64 = 25 * 1024 * 1024;
/// Max bytes returned inline as base64 when no `dest_path` is given (5 MiB).
pub const MAX_INLINE_BYTES: u64 = 5 * 1024 * 1024;
/// Max bytes accepted for an upload (25 MiB).
pub const MAX_UPLOAD_BYTES: u64 = 25 * 1024 * 1024;

const LIST_TIMEOUT_SECS: u64 = 30;
const TRANSFER_TIMEOUT_SECS: u64 = 60;
/// Refresh proactively when the token expires within this many seconds.
const REFRESH_SKEW_SECS: u64 = 120;

// ---------------------------------------------------------------------------
// DIAS_HOME + token persistence
// ---------------------------------------------------------------------------

/// Resolve `$DIAS_HOME` (`$DIAS_HOME` env, else `~/.dias`).
pub fn dias_home() -> Result<PathBuf, ToolError> {
    if let Some(home) = env::var_os("DIAS_HOME") {
        if !home.is_empty() {
            return Ok(PathBuf::from(home));
        }
    }
    dirs::home_dir()
        .map(|h| h.join(".dias"))
        .ok_or_else(|| ToolError::Other("cannot resolve home directory for DIAS_HOME".into()))
}

/// Extra directories (colon-separated absolute paths) the path guard allows,
/// from `DIAS_GDRIVE_ALLOWED_DIRS`.
fn extra_allowed_dirs() -> Vec<PathBuf> {
    env::var_os("DIAS_GDRIVE_ALLOWED_DIRS")
        .map(|v| env::split_paths(&v).collect())
        .unwrap_or_default()
}

/// Extra client credentials that may live inside the token file (`extra`),
/// used when the `DIAS_GOOGLE_CLIENT_ID` / `DIAS_GOOGLE_CLIENT_SECRET`
/// environment variables are absent.
#[derive(Clone, Serialize, Deserialize, Default)]
struct ExtraCreds {
    #[serde(default)]
    client_id: Option<String>,
    #[serde(default)]
    client_secret: Option<String>,
}

impl std::fmt::Debug for ExtraCreds {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExtraCreds")
            .field("client_id", &self.client_id)
            .field("client_secret", &self.client_secret.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

/// What is persisted to `$DIAS_HOME/connectors/gdrive.json` (mode 0600).
#[derive(Clone, Serialize, Deserialize)]
struct StoredToken {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    /// Unix timestamp (seconds) when `access_token` expires.
    expires_at: u64,
    #[serde(default)]
    extra: ExtraCreds,
}

impl std::fmt::Debug for StoredToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoredToken")
            .field("access_token", &"<redacted>")
            .field("refresh_token", &self.refresh_token.as_ref().map(|_| "<redacted>"))
            .field("expires_at", &self.expires_at)
            .field("extra", &self.extra)
            .finish()
    }
}

fn token_path() -> Result<PathBuf, ToolError> {
    Ok(dias_home()?.join("connectors").join("gdrive.json"))
}

fn read_stored() -> Result<Option<StoredToken>, ToolError> {
    let path = token_path()?;
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(ToolError::Io(e));
        }
    };
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|e| ToolError::Other(format!("corrupt token file {}: {e}", path.display())))
}

fn write_stored(tok: &StoredToken) -> Result<(), ToolError> {
    let path = token_path()?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let data = serde_json::to_vec_pretty(tok)
        .map_err(|e| ToolError::Other(format!("cannot serialize token: {e}")))?;
    let mut opts = OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(&path)?;
    use std::io::Write;
    f.write_all(&data)?;
    f.flush()?;
    Ok(())
}

fn remove_stored() -> Result<(), ToolError> {
    let path = token_path()?;
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(ToolError::Io(e)),
    }
}

// ---------------------------------------------------------------------------
// OAuth plumbing
// ---------------------------------------------------------------------------

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn redirect_uri() -> String {
    env::var("DIAS_GOOGLE_REDIRECT_URI").unwrap_or_else(|_| DEFAULT_REDIRECT_URI.to_string())
}

/// Resolve OAuth client credentials: env first, then the token file's `extra`.
fn resolve_client_creds() -> Result<(String, String), String> {
    let id = env::var("DIAS_GOOGLE_CLIENT_ID").ok().filter(|s| !s.is_empty());
    let secret = env::var("DIAS_GOOGLE_CLIENT_SECRET")
        .ok()
        .filter(|s| !s.is_empty());
    if let (Some(id), Some(secret)) = (id, secret) {
        return Ok((id, secret));
    }
    // UI-saved OAuth client credentials (Settings → Connectors → Google login).
    if let Some((cid, csec)) = load_oauth_client(CONNECTOR_ID) {
        return Ok((cid, csec));
    }
    match read_stored() {
        Ok(Some(stored)) => match (stored.extra.client_id, stored.extra.client_secret) {
            (Some(id), Some(secret)) if !id.is_empty() && !secret.is_empty() => Ok((id, secret)),
            _ => Err(missing_creds_msg()),
        },
        _ => Err(missing_creds_msg()),
    }
}

fn missing_creds_msg() -> String {
    "Google OAuth client credentials are not configured. Set DIAS_GOOGLE_CLIENT_ID and \
     DIAS_GOOGLE_CLIENT_SECRET (a Google Cloud OAuth 2.0 client with the Drive API enabled), \
     then reconnect."
        .to_string()
}

/// Minimal percent-encoder for query-string values (RFC 3986 unreserved set).
fn pct_encode(s: &str) -> String {
    const UNRESERVED: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_.~";
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if UNRESERVED.contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn build_connect_url(client_id: &str) -> String {
    build_connect_url_with_redirect(client_id, &redirect_uri())
}

/// Variant with an explicit redirect URI (one-click browser flow).
fn build_connect_url_with_redirect(client_id: &str, redirect_uri: &str) -> String {
    let params = [
        ("response_type", "code"),
        ("client_id", client_id),
        ("redirect_uri", redirect_uri),
        ("scope", SCOPES),
        ("access_type", "offline"),
        ("prompt", "consent"),
    ];
    let query = params
        .iter()
        .map(|(k, v)| format!("{k}={}", pct_encode(v)))
        .collect::<Vec<_>>()
        .join("&");
    format!("{AUTH_URL}?{query}")
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    expires_in: Option<u64>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    error_description: Option<String>,
}

impl std::fmt::Debug for TokenResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TokenResponse")
            .field("access_token", &"<redacted>")
            .field("refresh_token", &self.refresh_token.as_ref().map(|_| "<redacted>"))
            .field("expires_in", &self.expires_in)
            .field("error", &self.error)
            .field("error_description", &self.error_description)
            .finish()
    }
}

fn http_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::limited(10))
            .user_agent("dias-core-gdrive/0.1 (+https://github.com/TheOwlOps/Dias)")
            .build()
            .expect("gdrive reqwest client must build")
    })
}

/// Enforce a byte cap. Used for Content-Length pre-checks and while streaming.
fn check_limit(total: u64, limit: u64, what: &str) -> Result<(), ToolError> {
    if total > limit {
        return Err(ToolError::Http(format!(
            "{what} is too large ({total} bytes > {limit} byte limit); refusing"
        )));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Shared client state (token + auto-refresh)
// ---------------------------------------------------------------------------

struct ClientState {
    access_token: Option<String>,
    refresh_token: Option<String>,
    expires_at: u64,
    client_id: String,
    client_secret: String,
    connected: bool,
}

impl std::fmt::Debug for ClientState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClientState")
            .field("access_token", &self.access_token.as_ref().map(|_| "<redacted>"))
            .field("refresh_token", &self.refresh_token.as_ref().map(|_| "<redacted>"))
            .field("expires_at", &self.expires_at)
            .field("client_id", &"<redacted>")
            .field("client_secret", &"<redacted>")
            .field("connected", &self.connected)
            .finish()
    }
}

/// Shareable, `Send + Sync` handle used by all three tools.
#[derive(Clone, Debug)]
pub struct GDriveClient {
    state: Arc<Mutex<ClientState>>,
}

impl GDriveClient {
    fn new(state: ClientState) -> Self {
        Self {
            state: Arc::new(Mutex::new(state)),
        }
    }

    /// A client with no credentials and no token — every call fails honestly.
    pub fn disconnected() -> Self {
        Self::new(ClientState {
            access_token: None,
            refresh_token: None,
            expires_at: 0,
            client_id: String::new(),
            client_secret: String::new(),
            connected: false,
        })
    }

    /// Restore from the token file; `None` when never connected.
    pub fn from_token_file() -> Result<Option<Self>, ToolError> {
        let stored = match read_stored()? {
            Some(s) => s,
            None => return Ok(None),
        };
        // Keep the access token usable even if client creds are momentarily
        // unresolvable (refresh will then fail honestly when it is needed).
        let (client_id, client_secret) = resolve_client_creds().unwrap_or_default();
        Ok(Some(Self::new(ClientState {
            access_token: Some(stored.access_token),
            refresh_token: stored.refresh_token,
            expires_at: stored.expires_at,
            client_id,
            client_secret,
            connected: true,
        })))
    }

    pub fn is_connected(&self) -> bool {
        self.state
            .lock()
            .map(|s| s.connected && s.access_token.is_some())
            .unwrap_or(false)
    }

    fn not_connected_err() -> ToolError {
        ToolError::Other(
            "Google Drive is not connected. Run the OAuth flow: open connect_url(), \
             authorize, then call exchange_code() with the returned code."
                .to_string(),
        )
    }

    /// Valid Bearer token, refreshing automatically when expired or near expiry.
    pub async fn ensure_token(&self) -> Result<String, ToolError> {
        // Fast path: token present and fresh.
        {
            let guard = self
                .state
                .lock()
                .map_err(|e| ToolError::Other(format!("state lock poisoned: {e}")))?;
            if guard.connected {
                if let Some(tok) = guard.access_token.clone() {
                    if now_unix() + REFRESH_SKEW_SECS < guard.expires_at {
                        return Ok(tok);
                    }
                }
            } else {
                return Err(Self::not_connected_err());
            }
        }
        // Slow path: refresh outside the lock.
        self.refresh().await?;
        let guard = self
            .state
            .lock()
            .map_err(|e| ToolError::Other(format!("state lock poisoned: {e}")))?;
        guard
            .access_token
            .clone()
            .ok_or_else(Self::not_connected_err)
    }

    /// Exchange the refresh token for a new access token and persist it.
    async fn refresh(&self) -> Result<(), ToolError> {
        let (client_id, client_secret, refresh_token) = {
            let guard = self
                .state
                .lock()
                .map_err(|e| ToolError::Other(format!("state lock poisoned: {e}")))?;
            match guard.refresh_token.clone() {
                Some(rt) => (guard.client_id.clone(), guard.client_secret.clone(), rt),
                None => {
                    return Err(ToolError::Other(
                        "Google Drive session expired and no refresh token is stored; \
                         reconnect via the OAuth flow."
                            .to_string(),
                    ))
                }
            }
        };
        let form = [
            ("client_id", client_id.as_str()),
            ("client_secret", client_secret.as_str()),
            ("refresh_token", refresh_token.as_str()),
            ("grant_type", "refresh_token"),
        ];
        let resp = http_client()
            .post(TOKEN_URL)
            .form(&form)
            .send()
            .await
            .map_err(|e| ToolError::Http(format!("token refresh failed: {e}")))?;
        let status = resp.status();
        let body: TokenResponse = resp
            .json()
            .await
            .map_err(|e| ToolError::Http(format!("bad token response: {e}")))?;
        if !status.is_success() {
            return Err(ToolError::Http(format!(
                "token refresh rejected ({}): {}",
                status,
                body.error_description
                    .or(body.error)
                    .unwrap_or_else(|| "unknown error".into())
            )));
        }
        let expires_at = now_unix() + body.expires_in.unwrap_or(3600);
        let mut guard = self
            .state
            .lock()
            .map_err(|e| ToolError::Other(format!("state lock poisoned: {e}")))?;
        // Google may omit refresh_token on refresh; keep the old one.
        let refresh_token = body.refresh_token.or(Some(refresh_token));
        write_stored(&StoredToken {
            access_token: body.access_token.clone(),
            refresh_token: refresh_token.clone(),
            expires_at,
            extra: ExtraCreds {
                client_id: Some(guard.client_id.clone()),
                client_secret: Some(guard.client_secret.clone()),
            },
        })?;
        guard.access_token = Some(body.access_token);
        guard.refresh_token = refresh_token;
        guard.expires_at = expires_at;
        guard.connected = true;
        Ok(())
    }

    /// Store a freshly exchanged token (called by `exchange_code`).
    fn store_fresh(
        &self,
        body: TokenResponse,
        client_id: String,
        client_secret: String,
    ) -> Result<(), ToolError> {
        let expires_at = now_unix() + body.expires_in.unwrap_or(3600);
        let stored = StoredToken {
            access_token: body.access_token.clone(),
            refresh_token: body.refresh_token.clone(),
            expires_at,
            extra: ExtraCreds {
                client_id: Some(client_id.clone()),
                client_secret: Some(client_secret.clone()),
            },
        };
        // Persist first: an in-memory-only token would silently die on restart.
        write_stored(&stored)?;
        let mut guard = self
            .state
            .lock()
            .map_err(|e| ToolError::Other(format!("state lock poisoned: {e}")))?;
        guard.access_token = Some(body.access_token);
        guard.refresh_token = body.refresh_token;
        guard.expires_at = expires_at;
        guard.client_id = client_id;
        guard.client_secret = client_secret;
        guard.connected = true;
        Ok(())
    }

    fn clear(&self) {
        if let Ok(mut guard) = self.state.lock() {
            guard.access_token = None;
            guard.refresh_token = None;
            guard.expires_at = 0;
            guard.connected = false;
        }
    }
}

// ---------------------------------------------------------------------------
// Path traversal guard
// ---------------------------------------------------------------------------

/// Resolve `raw` to an absolute path that is guaranteed to sit inside
/// `$DIAS_HOME` or one of `DIAS_GDRIVE_ALLOWED_DIRS`.
///
/// * Relative paths are resolved against `$DIAS_HOME`.
/// * The parent directory is created if missing, then canonicalized; the final
///   path must start with a canonical allowed base.
/// * Empty file names, `.`/`..` file names and absolute-escaping `..` chains
///   are rejected.
pub fn guard_dest_path(raw: &str) -> Result<PathBuf, ToolError> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err(ToolError::InvalidArgs(
            "dest_path must not be empty".into(),
        ));
    }
    let dias = dias_home()?;
    let candidate = {
        let p = PathBuf::from(raw);
        if p.is_absolute() {
            p
        } else {
            dias.join(p)
        }
    };
    let file_name = candidate
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| ToolError::InvalidArgs("dest_path must end in a file name".into()))?;
    if matches!(file_name, "." | "..") {
        return Err(ToolError::Blocked(
            "dest_path must not be '.' or '..'".into(),
        ));
    }
    if candidate.components().any(|c| matches!(c, Component::ParentDir)) {
        // Reject literal `..` before canonicalization; symlinks are handled
        // by the canonicalize-then-prefix check below.
        return Err(ToolError::Blocked(
            "dest_path must not contain '..'".into(),
        ));
    }

    let parent = candidate
        .parent()
        .ok_or_else(|| ToolError::InvalidArgs("dest_path has no parent directory".into()))?;
    std::fs::create_dir_all(parent).map_err(ToolError::Io)?;
    let canon_parent = parent.canonicalize().map_err(ToolError::Io)?;

    let mut bases: Vec<PathBuf> = Vec::new();
    if let Ok(canon_dias) = dias.canonicalize() {
        bases.push(canon_dias);
    } else {
        // DIAS_HOME itself may not exist yet (fresh install); fall back to
        // the joined (non-canonical) path for the prefix check.
        bases.push(dias.clone());
    }
    for extra in extra_allowed_dirs() {
        match extra.canonicalize() {
            Ok(c) => bases.push(c),
            Err(_) => bases.push(extra),
        }
    }

    let allowed = bases.iter().any(|b| canon_parent.starts_with(b));
    if !allowed {
        return Err(ToolError::Blocked(format!(
            "dest_path '{}' is outside $DIAS_HOME and DIAS_GDRIVE_ALLOWED_DIRS; refusing",
            candidate.display()
        )));
    }
    Ok(canon_parent.join(file_name))
}

// ---------------------------------------------------------------------------
// API helpers
// ---------------------------------------------------------------------------

/// Map a non-2xx Drive response into an honest, actionable error.
fn api_error(status: reqwest::StatusCode, body: String) -> ToolError {
    let hint = match status.as_u16() {
        401 => " (access token rejected — it may have expired; it will be refreshed automatically on the next call, or reconnect via OAuth)",
        403 => " (forbidden — check the Drive scopes granted and that the file is shared with this account)",
        404 => " (not found — wrong file id, or the file is not shared with this account)",
        429 => " (rate limited — back off and retry)",
        _ => "",
    };
    let snippet: String = body.chars().take(300).collect();
    ToolError::Http(format!("Drive API error {status}{hint}: {snippet}"))
}

#[derive(Debug, Deserialize)]
struct DriveFile {
    id: String,
    name: String,
    #[serde(rename = "mimeType")]
    mime_type: String,
    #[serde(default)]
    size: Option<String>,
    #[serde(rename = "modifiedTime")]
    modified_time: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ListResponse {
    #[serde(default)]
    files: Vec<DriveFile>,
    #[serde(rename = "nextPageToken")]
    next_page_token: Option<String>,
}

fn drive_file_json(f: &DriveFile) -> Value {
    json!({
        "id": f.id,
        "name": f.name,
        "mime_type": f.mime_type,
        "size": f.size.as_ref().and_then(|s| s.parse::<u64>().ok()),
        "modified_time": f.modified_time,
    })
}

// ---------------------------------------------------------------------------
// Tool: gdrive_list
// ---------------------------------------------------------------------------

/// List files in Google Drive (Drive `files.list`).
pub struct GDriveList {
    client: GDriveClient,
}

impl GDriveList {
    pub fn new(client: GDriveClient) -> Self {
        Self { client }
    }
}

#[async_trait]
impl Tool for GDriveList {
    fn name(&self) -> &str {
        "gdrive_list"
    }

    fn description(&self) -> &str {
        "List files in Google Drive. `query` uses Drive search syntax \
         (default \"trashed=false\"). Returns id, name, mime_type, size and \
         modified_time for each file."
    }

    fn schema(&self) -> Value {
        schema_of(
            &[
                (
                    "query",
                    "string",
                    "Drive search syntax, e.g. \"name contains 'report' and trashed=false\" \
                     (default \"trashed=false\")",
                ),
                (
                    "page_size",
                    "integer",
                    "Max files to return (default 20, max 100)",
                ),
            ],
            &[],
        )
    }

    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let token = self.client.ensure_token().await?;
        let query = args
            .get("query")
            .and_then(Value::as_str)
            .unwrap_or("trashed=false");
        let page_size = opt_u64(&args, "page_size", 20).clamp(1, 100);

        let url = format!(
            "{DRIVE_API}/files?q={}&pageSize={page_size}&orderBy=modifiedTime%20desc&fields={}",
            pct_encode(query),
            pct_encode("files(id,name,mimeType,size,modifiedTime),nextPageToken"),
        );

        let work = async {
            let resp = http_client()
                .get(&url)
                .bearer_auth(&token)
                .send()
                .await
                .map_err(|e| ToolError::Http(format!("gdrive_list request failed: {e}")))?;
            let status = resp.status();
            if !status.is_success() {
                let body = resp.text().await.unwrap_or_default();
                return Err(api_error(status, body));
            }
            let parsed: ListResponse = resp
                .json()
                .await
                .map_err(|e| ToolError::Http(format!("bad list response: {e}")))?;
            let files: Vec<Value> = parsed.files.iter().map(drive_file_json).collect();
            Ok::<Value, ToolError>(json!({
                "files": files,
                "count": files.len(),
                "has_more": parsed.next_page_token.is_some(),
            }))
        };
        tokio::time::timeout(Duration::from_secs(LIST_TIMEOUT_SECS), work)
            .await
            .map_err(|_| ToolError::Timeout(LIST_TIMEOUT_SECS))?
    }
}

// ---------------------------------------------------------------------------
// Tool: gdrive_download
// ---------------------------------------------------------------------------

/// Download a Drive file: to `dest_path` (guarded), or inline as base64.
pub struct GDriveDownload {
    client: GDriveClient,
}

impl GDriveDownload {
    pub fn new(client: GDriveClient) -> Self {
        Self { client }
    }
}

#[async_trait]
impl Tool for GDriveDownload {
    fn name(&self) -> &str {
        "gdrive_download"
    }

    fn description(&self) -> &str {
        "Download a Google Drive file. For large files always use `dest_path`.  With `dest_path` the file is saved \
         inside $DIAS_HOME (or DIAS_GDRIVE_ALLOWED_DIRS); without it, the \
         content is returned inline as base64 (files up to 5 MiB). Downloads \
         are capped at 25 MiB."
    }

    fn schema(&self) -> Value {
        schema_of(
            &[
                ("file_id", "string", "Drive file id to download"),
                (
                    "dest_path",
                    "string",
                    "Local destination path (must be inside $DIAS_HOME). \
                     Omit to get base64 inline (max 5 MiB).",
                ),
            ],
            &["file_id"],
        )
    }

    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let file_id = req_str(&args, "file_id")?;
        let dest = match args.get("dest_path").and_then(Value::as_str) {
            Some(p) => Some(guard_dest_path(p)?),
            None => None,
        };
        let token = self.client.ensure_token().await?;
        let limit = if dest.is_some() {
            MAX_DOWNLOAD_BYTES
        } else {
            MAX_INLINE_BYTES
        };

        let work = async {
            let url = format!("{DRIVE_API}/files/{}?alt=media", pct_encode(&file_id));
            let resp = http_client()
                .get(&url)
                .bearer_auth(&token)
                .send()
                .await
                .map_err(|e| ToolError::Http(format!("gdrive_download request failed: {e}")))?;
            let status = resp.status();
            if !status.is_success() {
                let body = resp.text().await.unwrap_or_default();
                if status.as_u16() == 400 && body.contains("export") {
                    return Err(ToolError::Other(
                        "this is a native Google Docs/Sheets/Slides file; direct download is \
                         not supported (use files.export, which this connector does not expose)."
                            .to_string(),
                    ));
                }
                return Err(api_error(status, body));
            }
            let mime_type = resp
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("application/octet-stream")
                .to_string();
            if let Some(len) = resp.content_length() {
                check_limit(len, limit, "file")?;
            }

            let mut total: u64 = 0;
            let mut stream = resp.bytes_stream();

            match dest {
                Some(path) => {
                    let mut file = tokio::fs::File::create(&path)
                        .await
                        .map_err(ToolError::Io)?;
                    while let Some(chunk) = stream.next().await {
                        let chunk =
                            chunk.map_err(|e| ToolError::Http(format!("download failed: {e}")))?;
                        total += chunk.len() as u64;
                        check_limit(total, limit, "file")?;
                        file.write_all(&chunk).await.map_err(ToolError::Io)?;
                    }
                    file.flush().await.map_err(ToolError::Io)?;
                    Ok::<Value, ToolError>(json!({
                        "file_id": file_id,
                        "dest_path": path.to_string_lossy(),
                        "bytes": total,
                        "mime_type": mime_type,
                    }))
                }
                None => {
                    let mut buf: Vec<u8> = Vec::new();
                    while let Some(chunk) = stream.next().await {
                        let chunk =
                            chunk.map_err(|e| ToolError::Http(format!("download failed: {e}")))?;
                        total += chunk.len() as u64;
                        check_limit(total, limit, "inline file")?;
                        buf.extend_from_slice(&chunk);
                    }
                    Ok::<Value, ToolError>(json!({
                        "file_id": file_id,
                        "bytes": total,
                        "mime_type": mime_type,
                        "encoding": "base64",
                        "data": base64::Engine::encode(
                            &base64::engine::general_purpose::STANDARD, &buf),
                    }))
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(TRANSFER_TIMEOUT_SECS), work)
            .await
            .map_err(|_| ToolError::Timeout(TRANSFER_TIMEOUT_SECS))?
    }
}

// ---------------------------------------------------------------------------
// Tool: gdrive_upload
// ---------------------------------------------------------------------------

/// Upload a local file to Google Drive (multipart upload, 25 MiB cap).
pub struct GDriveUpload {
    client: GDriveClient,
}

impl GDriveUpload {
    pub fn new(client: GDriveClient) -> Self {
        Self { client }
    }
}

/// Build a `multipart/related` body: JSON metadata part + binary media part.
fn build_multipart_body(metadata: &Value, file_bytes: &[u8], boundary: &str) -> Vec<u8> {
    let meta = serde_json::to_vec(metadata).unwrap_or_default();
    let mut body = Vec::with_capacity(meta.len() + file_bytes.len() + 256);
    body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    body.extend_from_slice(b"Content-Type: application/json; charset=UTF-8\r\n\r\n");
    body.extend_from_slice(&meta);
    body.extend_from_slice(format!("\r\n--{boundary}\r\n").as_bytes());
    body.extend_from_slice(b"Content-Type: application/octet-stream\r\n\r\n");
    body.extend_from_slice(file_bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    body
}

#[async_trait]
impl Tool for GDriveUpload {
    fn name(&self) -> &str {
        "gdrive_upload"
    }

    fn description(&self) -> &str {
        "Upload a local file to Google Drive (multipart upload). The source \
         path must be inside $DIAS_HOME (or DIAS_GDRIVE_ALLOWED_DIRS). Files \
         larger than 25 MiB are refused."
    }

    fn schema(&self) -> Value {
        schema_of(
            &[
                ("path", "string", "Local file to upload (inside $DIAS_HOME)"),
                (
                    "name",
                    "string",
                    "Drive file name (defaults to the local file name)",
                ),
                ("folder_id", "string", "Drive folder id to upload into"),
            ],
            &["path"],
        )
    }

    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let raw_path = req_str(&args, "path")?;
        // Same traversal guard as downloads: never exfiltrate files from
        // outside the workspace.
        let path = guard_dest_path(&raw_path)?;
        let token = self.client.ensure_token().await?;

        let name = match args.get("name").and_then(Value::as_str) {
            Some(n) if !n.trim().is_empty() => n.trim().to_string(),
            _ => path
                .file_name()
                .and_then(|s| s.to_str())
                .ok_or_else(|| ToolError::InvalidArgs("cannot derive a file name".into()))?
                .to_string(),
        };
        let folder_id = args.get("folder_id").and_then(Value::as_str);

        let work = async {
            let meta_len = tokio::fs::metadata(&path)
                .await
                .map_err(ToolError::Io)?
                .len();
            check_limit(meta_len, MAX_UPLOAD_BYTES, "upload file")?;
            let bytes = tokio::fs::read(&path).await.map_err(ToolError::Io)?;
            check_limit(bytes.len() as u64, MAX_UPLOAD_BYTES, "upload file")?;

            let boundary = format!("dias-gdrive-{}", now_unix());
            let mut metadata = serde_json::Map::new();
            metadata.insert("name".into(), json!(name));
            if let Some(fid) = folder_id {
                metadata.insert("parents".into(), json!([fid]));
            }
            let body = build_multipart_body(&Value::Object(metadata), &bytes, &boundary);
            let url = format!(
                "{UPLOAD_API}/files?uploadType=multipart&fields={}",
                pct_encode("id,name,size,mimeType,webViewLink")
            );

            let resp = http_client()
                .post(&url)
                .bearer_auth(&token)
                .header(
                    reqwest::header::CONTENT_TYPE,
                    format!("multipart/related; boundary={boundary}"),
                )
                .body(body)
                .send()
                .await
                .map_err(|e| ToolError::Http(format!("gdrive_upload request failed: {e}")))?;
            let status = resp.status();
            if !status.is_success() {
                let body = resp.text().await.unwrap_or_default();
                return Err(api_error(status, body));
            }
            #[derive(Deserialize)]
            struct Uploaded {
                id: String,
                name: String,
                #[serde(default)]
                size: Option<String>,
                #[serde(rename = "mimeType", default)]
                mime_type: Option<String>,
                #[serde(rename = "webViewLink", default)]
                web_view_link: Option<String>,
            }
            let up: Uploaded = resp
                .json()
                .await
                .map_err(|e| ToolError::Http(format!("bad upload response: {e}")))?;
            Ok::<Value, ToolError>(json!({
                "id": up.id,
                "name": up.name,
                "size": up.size.as_ref().and_then(|s| s.parse::<u64>().ok()),
                "mime_type": up.mime_type,
                "web_view_link": up.web_view_link,
            }))
        };
        tokio::time::timeout(Duration::from_secs(TRANSFER_TIMEOUT_SECS), work)
            .await
            .map_err(|_| ToolError::Timeout(TRANSFER_TIMEOUT_SECS))?
    }
}

// ---------------------------------------------------------------------------
// Connector implementation
// ---------------------------------------------------------------------------

/// Google Drive connector: OAuth2 connect flow + tool registration.
#[derive(Clone, Debug)]
pub struct GDriveConnector {
    client: GDriveClient,
}

impl GDriveConnector {
    /// Load from the token file when present; otherwise start disconnected.
    pub fn new() -> Self {
        let client = GDriveClient::from_token_file()
            .ok()
            .flatten()
            .unwrap_or_else(GDriveClient::disconnected);
        Self { client }
    }

    /// Access to the shared client (used by tests and `register_tools`).
    pub fn client(&self) -> GDriveClient {
        self.client.clone()
    }
}

impl Default for GDriveConnector {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Connector for GDriveConnector {
    fn id(&self) -> &'static str {
        "gdrive"
    }

    fn name(&self) -> &'static str {
        "Google Drive"
    }

    fn description(&self) -> &'static str {
        "List, download and upload files in Google Drive via OAuth2."
    }

    fn auth_kind(&self) -> &'static str {
        "oauth2"
    }

    fn is_connected(&self) -> bool {
        self.client.is_connected()
    }

    fn connect_url(&self) -> Result<String, String> {
        let (client_id, _) = resolve_client_creds()?;
        Ok(build_connect_url(&client_id))
    }

    fn oauth_authorize_url(&self, redirect_uri: &str, state: &str) -> Result<String, String> {
        let (client_id, _) = resolve_client_creds().map_err(|_| {
            "Google OAuth client is not configured: enter your Client ID and Client Secret \
             in the connector settings first (Google Cloud → OAuth 2.0 client)"
                .to_string()
        })?;
        // `state` is a server-minted single-use CSRF token (see
        // `crate::server::oauth_state`); the callback verifies it before
        // exchanging the code.
        Ok(format!(
            "{}&state={}",
            build_connect_url_with_redirect(&client_id, redirect_uri),
            pct_encode(state)
        ))
    }

    async fn exchange_code(&mut self, code: &str) -> Result<(), String> {
        let redirect = redirect_uri();
        self.exchange_code_with_redirect(code, &redirect).await
    }

    async fn exchange_code_with_redirect(
        &mut self,
        code: &str,
        redirect_uri: &str,
    ) -> Result<(), String> {
        let code = code.trim();
        if code.is_empty() {
            return Err("authorization code must not be empty".into());
        }
        let (client_id, client_secret) = resolve_client_creds()?;
        let form = [
            ("code", code),
            ("client_id", client_id.as_str()),
            ("client_secret", client_secret.as_str()),
            ("redirect_uri", redirect_uri),
            ("grant_type", "authorization_code"),
        ];
        let resp = http_client()
            .post(TOKEN_URL)
            .form(&form)
            .send()
            .await
            .map_err(|e| format!("token exchange failed: {e}"))?;
        let status = resp.status();
        let body: TokenResponse = resp
            .json()
            .await
            .map_err(|e| format!("bad token response: {e}"))?;
        if !status.is_success() {
            return Err(format!(
                "token exchange rejected ({}): {}",
                status,
                body.error_description
                    .or(body.error)
                    .unwrap_or_else(|| "unknown error".into())
            ));
        }
        if body.refresh_token.is_none() {
            // Without a refresh token the session dies with the access token.
            // Still usable, but warn honestly.
            eprintln!(
                "warning: Google did not return a refresh_token (re-authorize with \
                 prompt=consent if sessions keep expiring)"
            );
        }
        self.client
            .store_fresh(body, client_id, client_secret)
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    fn disconnect(&mut self) -> Result<(), String> {
        remove_stored().map_err(|e| e.to_string())?;
        self.client.clear();
        Ok(())
    }

    fn register_tools(&self, reg: &mut ToolRegistry) {
        reg.register("connectors", GDriveList::new(self.client.clone()));
        reg.register("connectors", GDriveDownload::new(self.client.clone()));
        reg.register("connectors", GDriveUpload::new(self.client.clone()));
    }
}

// ---------------------------------------------------------------------------
// Tests (offline)
// ---------------------------------------------------------------------------


#[cfg(test)]
#[path = "gdrive_tests.rs"]
mod tests;
