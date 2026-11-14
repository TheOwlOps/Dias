//! MCP OAuth — the standard authorization flow for hosted (remote)
//! MCP servers: RFC 9728 protected-resource discovery, RFC 8414
//! authorization-server metadata, RFC 7591 dynamic client
//! registration, authorization-code + PKCE (RFC 7636), and the
//! RFC 8707 `resource` parameter binding every token to the one MCP
//! server it was issued for.
//!
//! Layering: this module is the *protocol + store* half. It knows
//! nothing about Boom's HTTP server or UI. boom-core's routes drive
//! the browser half (authorize URL → loopback callback → exchange)
//! through these functions, and [`crate::client::McpManager`]
//! consumes the store at connect time (inject + refresh). Tokens
//! live ONLY here: `$BOOM_HOME/mcp_oauth.json` next to `mcp.json`,
//! written with the same atomic-0600 discipline as `mcp.json` /
//! `mcp_approvals.json`, never copied into `McpServerConfig` (whose
//! canonical form is hashed by the approval baseline — a rotating
//! token in the config would pause the server against itself on
//! every refresh), never logged, never returned by any API.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{OnceLock, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::Digest;

use crate::error::McpError;

/// Deadline for every OAuth protocol call (discovery, DCR, token).
const HTTP_TIMEOUT: Duration = Duration::from_secs(30);
/// Refresh this long before the stated expiry (the gmail
/// connector's skew precedent).
const EXPIRY_SKEW_SECS: i64 = 60;

static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();

/// The OAuth protocol HTTP client. Deliberately NOT the MCP
/// transport client: that one is `.no_proxy()` for
/// operator-configured endpoints, while vendor authorization
/// servers are public internet endpoints reached like the
/// connectors reach Google (system proxy honoured).
pub fn http_client() -> reqwest::Client {
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .timeout(HTTP_TIMEOUT)
                .user_agent("boom-mcp-oauth/0.1 (+https://github.com/TheOwlOps/Boom)")
                .build()
                .expect("mcp oauth reqwest client must build")
        })
        .clone()
}

pub(crate) fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn b64url(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

fn random_b64url(bytes: usize) -> Result<String, McpError> {
    let mut buf = vec![0u8; bytes];
    getrandom::getrandom(&mut buf)
        .map_err(|e| McpError::Other(format!("mcp oauth: randomness unavailable: {e}")))?;
    Ok(b64url(&buf))
}

/// Minimal percent-encoder for OAuth query/form values (the
/// connectors' `urlencode` twin — same unreserved set).
pub(crate) fn urlencode(s: &str) -> String {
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

fn form_encode(pairs: &[(&str, &str)]) -> String {
    pairs
        .iter()
        .map(|(k, v)| format!("{}={}", urlencode(k), urlencode(v)))
        .collect::<Vec<_>>()
        .join("&")
}

// ---------------------------------------------------------------------
// Discovery (RFC 9728 + RFC 8414 / OIDC)
// ---------------------------------------------------------------------

/// Everything the flow needs about one protected MCP resource,
/// gathered by discovery. Endpoint URLs are the vendor's own, from
/// its metadata documents — never constructed by string surgery
/// beyond the well-known lookups that located them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OAuthDiscovery {
    /// The MCP server URL the tokens are bound to (RFC 8707).
    pub resource: String,
    pub issuer: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    /// `None` → the vendor demands a pre-registered client
    /// (owner-supplied credentials; class (b) in the design doc).
    pub registration_endpoint: Option<String>,
    /// Scopes the resource's PRM document advertises.
    pub scopes: Vec<String>,
    /// `token_endpoint_auth_methods_supported` (empty when the AS
    /// metadata omits it).
    pub token_auth_methods: Vec<String>,
    pub resource_parameter_supported: bool,
}

#[derive(Deserialize)]
struct ProtectedResourceMetadata {
    #[serde(default)]
    resource: Option<String>,
    #[serde(default)]
    authorization_servers: Vec<String>,
    #[serde(default)]
    scopes_supported: Vec<String>,
}

#[derive(Deserialize)]
struct AuthServerMetadata {
    #[serde(default)]
    issuer: Option<String>,
    authorization_endpoint: String,
    token_endpoint: String,
    #[serde(default)]
    registration_endpoint: Option<String>,
    #[serde(default)]
    code_challenge_methods_supported: Vec<String>,
    #[serde(default)]
    token_endpoint_auth_methods_supported: Vec<String>,
    #[serde(default)]
    resource_parameter_supported: bool,
}

/// Parse the `resource_metadata` URL out of a `WWW-Authenticate`
/// header value. Handles the header's usual shape
/// (`Bearer realm="…", resource_metadata="…", scope="…"`) without a
/// regex: find the key, then read its quoted string.
pub fn parse_resource_metadata_url(www_authenticate: &str) -> Option<String> {
    let idx = www_authenticate.find("resource_metadata")?;
    let rest = &www_authenticate[idx + "resource_metadata".len()..];
    let rest = rest.trim_start().strip_prefix('=')?.trim_start();
    let rest = rest.strip_prefix('"')?;
    let end = rest.find('"')?;
    let url = &rest[..end];
    (!url.is_empty()).then(|| url.to_string())
}

/// Well-known PRM candidates for a resource URL, most specific
/// first (RFC 9728 §3.1 path insertion, then the bare document).
fn prm_candidates(resource_url: &str) -> Vec<String> {
    let Ok(u) = reqwest::Url::parse(resource_url) else {
        return Vec::new();
    };
    let origin = format!("{}://{}", u.scheme(), u.authority());
    let path = u.path().trim_end_matches('/');
    let mut out = Vec::new();
    if !path.is_empty() {
        out.push(format!(
            "{origin}/.well-known/oauth-protected-resource{path}"
        ));
    }
    out.push(format!("{origin}/.well-known/oauth-protected-resource"));
    out
}

/// AS-metadata candidates for an issuer, in probe order: RFC 8414
/// appended + path-inserted, then the OIDC discovery equivalents
/// (Todoist answers only the OIDC path).
fn as_metadata_candidates(issuer: &str) -> Vec<String> {
    let issuer = issuer.trim_end_matches('/');
    let Ok(u) = reqwest::Url::parse(issuer) else {
        return Vec::new();
    };
    let origin = format!("{}://{}", u.scheme(), u.authority());
    let path = u.path().trim_end_matches('/');
    let mut out = vec![
        format!("{issuer}/.well-known/oauth-authorization-server"),
        format!("{origin}/.well-known/oauth-authorization-server{path}"),
        format!("{issuer}/.well-known/openid-configuration"),
        format!("{origin}/.well-known/openid-configuration{path}"),
    ];
    out.dedup();
    out
}

async fn get_json(client: &reqwest::Client, url: &str) -> Result<Value, McpError> {
    let resp = client
        .get(url)
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|e| McpError::Other(format!("mcp oauth: GET {url} failed: {e}")))?;
    let status = resp.status();
    let text = resp
        .text()
        .await
        .map_err(|e| McpError::Other(format!("mcp oauth: GET {url} body failed: {e}")))?;
    if !status.is_success() {
        return Err(McpError::Other(format!(
            "mcp oauth: GET {url} returned HTTP {status}"
        )));
    }
    serde_json::from_str(&text)
        .map_err(|e| McpError::Other(format!("mcp oauth: GET {url} returned invalid JSON: {e}")))
}

/// Full discovery for one MCP resource URL. Errors (all
/// secret-free) mean "the standard flow is not available here" —
/// callers surface them honestly instead of guessing.
pub async fn discover(
    client: &reqwest::Client,
    resource_url: &str,
) -> Result<OAuthDiscovery, McpError> {
    // 1. Challenge the resource: a hosted OAuth server answers 401
    //    with the PRM pointer in WWW-Authenticate.
    let mut prm_url: Option<String> = None;
    let probe = client
        .post(resource_url)
        .header("Accept", "application/json, text/event-stream")
        .header("Content-Type", "application/json")
        .body(
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-03-26",
                    "capabilities": {},
                    "clientInfo": {"name": "Boom", "version": env!("CARGO_PKG_VERSION")}
                }
            })
            .to_string(),
        )
        .send()
        .await
        .map_err(|e| McpError::Other(format!("mcp oauth: probe of {resource_url} failed: {e}")))?;
    if let Some(h) = probe
        .headers()
        .get(reqwest::header::WWW_AUTHENTICATE)
        .and_then(|v| v.to_str().ok())
    {
        prm_url = parse_resource_metadata_url(h);
    }
    let _ = probe.text().await;
    let mut candidates: Vec<String> = Vec::new();
    if let Some(u) = prm_url {
        candidates.push(u);
    }
    candidates.extend(prm_candidates(resource_url));

    // 2. Protected-resource metadata → the authorization server(s).
    let mut prm: Option<ProtectedResourceMetadata> = None;
    let mut last_err = String::new();
    for cand in &candidates {
        match get_json(client, cand).await {
            Ok(v) => match serde_json::from_value::<ProtectedResourceMetadata>(v) {
                Ok(parsed) if !parsed.authorization_servers.is_empty() => {
                    prm = Some(parsed);
                    break;
                }
                Ok(_) => last_err = format!("{cand}: no authorization_servers listed"),
                Err(e) => last_err = e.to_string(),
            },
            Err(e) => last_err = e.to_string(),
        }
    }
    let prm = prm.ok_or_else(|| {
        McpError::Other(format!(
            "mcp oauth: {resource_url} does not publish OAuth resource metadata ({last_err})"
        ))
    })?;
    let issuer = prm.authorization_servers[0].clone();

    // 3. Authorization-server metadata (RFC 8414 / OIDC discovery).
    let mut asm: Option<AuthServerMetadata> = None;
    let mut last_err = String::new();
    for cand in as_metadata_candidates(&issuer) {
        match get_json(client, &cand).await {
            Ok(v) => match serde_json::from_value::<AuthServerMetadata>(v.clone()) {
                Ok(parsed) => {
                    asm = Some(parsed);
                    break;
                }
                Err(e) => last_err = format!("{cand}: {e}"),
            },
            Err(e) => last_err = e.to_string(),
        }
    }
    let asm = asm.ok_or_else(|| {
        McpError::Other(format!(
            "mcp oauth: authorization server {issuer} does not publish usable metadata ({last_err})"
        ))
    })?;
    if !asm
        .code_challenge_methods_supported
        .iter()
        .any(|m| m == "S256")
    {
        return Err(McpError::Other(format!(
            "mcp oauth: authorization server {issuer} does not support PKCE S256 — refusing to run a weaker flow"
        )));
    }
    Ok(OAuthDiscovery {
        resource: prm
            .resource
            .filter(|r| !r.is_empty())
            .unwrap_or_else(|| resource_url.to_string()),
        issuer: asm.issuer.filter(|i| !i.is_empty()).unwrap_or(issuer),
        authorization_endpoint: asm.authorization_endpoint,
        token_endpoint: asm.token_endpoint,
        registration_endpoint: asm.registration_endpoint.filter(|u| !u.is_empty()),
        scopes: prm.scopes_supported,
        token_auth_methods: asm.token_endpoint_auth_methods_supported,
        resource_parameter_supported: asm.resource_parameter_supported,
    })
}

// ---------------------------------------------------------------------
// PKCE + authorize URL (RFC 7636 / RFC 8707)
// ---------------------------------------------------------------------

/// A PKCE pair. The verifier is a server-side secret: it lives in
/// the pending-flow map in boom-core and is never rendered, logged,
/// or sent anywhere except the token exchange.
#[derive(Clone)]
pub struct Pkce {
    pub verifier: String,
    pub challenge: String,
}

impl std::fmt::Debug for Pkce {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pkce")
            .field("verifier", &"<redacted>")
            .field("challenge", &self.challenge)
            .finish()
    }
}

pub fn generate_pkce() -> Result<Pkce, McpError> {
    let verifier = random_b64url(32)?;
    let challenge = b64url(&sha2::Sha256::digest(verifier.as_bytes()));
    Ok(Pkce {
        verifier,
        challenge,
    })
}

/// S256 challenge for a verifier (split out so the RFC 7636 test
/// vector can pin it).
pub fn pkce_challenge(verifier: &str) -> String {
    b64url(&sha2::Sha256::digest(verifier.as_bytes()))
}

/// Build the vendor consent URL the owner's browser is sent to.
pub fn build_authorize_url(
    disc: &OAuthDiscovery,
    client_id: &str,
    redirect_uri: &str,
    state: &str,
    pkce: &Pkce,
) -> String {
    let mut pairs: Vec<(&str, &str)> = vec![
        ("response_type", "code"),
        ("client_id", client_id),
        ("redirect_uri", redirect_uri),
        ("state", state),
        ("code_challenge", &pkce.challenge),
        ("code_challenge_method", "S256"),
        ("resource", &disc.resource),
    ];
    let scope = disc.scopes.join(" ");
    if !scope.is_empty() {
        pairs.push(("scope", &scope));
    }
    format!(
        "{}?{}",
        disc.authorization_endpoint,
        form_encode(&pairs)
    )
}

// ---------------------------------------------------------------------
// Client registration (RFC 7591) + owner-supplied clients
// ---------------------------------------------------------------------

/// A client identity Boom uses at one authorization server.
#[derive(Clone, Serialize, Deserialize)]
pub struct ClientCreds {
    pub client_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    /// `"dcr"` (registered by Boom) or `"owner"` (pasted by the
    /// owner from their own vendor app registration).
    pub source: String,
}

impl std::fmt::Debug for ClientCreds {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClientCreds")
            .field("client_id", &self.client_id)
            .field(
                "client_secret",
                &self.client_secret.as_ref().map(|_| "<redacted>"),
            )
            .field("source", &self.source)
            .finish()
    }
}

/// Register Boom as a client at the AS (RFC 7591). Public-client
/// (`none`) whenever the AS allows it; `client_secret_post` when
/// the AS issues only confidential clients (Figma/GitLab/Supabase
/// shape — the returned secret is stored in the OAuth store and
/// presented at the token endpoint, never anywhere else).
pub async fn register_client(
    client: &reqwest::Client,
    disc: &OAuthDiscovery,
    redirect_uri: &str,
) -> Result<ClientCreds, McpError> {
    let reg_url = disc.registration_endpoint.as_deref().ok_or_else(|| {
        McpError::Other(format!(
            "mcp oauth: {} offers no dynamic client registration",
            disc.issuer
        ))
    })?;
    let auth_method = if disc.token_auth_methods.iter().any(|m| m == "none") {
        "none"
    } else {
        "client_secret_post"
    };
    let body = json!({
        "client_name": "Boom",
        "redirect_uris": [redirect_uri],
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "token_endpoint_auth_method": auth_method,
    });
    let resp = client
        .post(reg_url)
        .header("Accept", "application/json")
        .json(&body)
        .send()
        .await
        .map_err(|e| McpError::Other(format!("mcp oauth: registration at {reg_url} failed: {e}")))?;
    let status = resp.status();
    let text = resp.text().await.map_err(|e| {
        McpError::Other(format!("mcp oauth: registration at {reg_url} body failed: {e}"))
    })?;
    if !status.is_success() {
        let detail = oauth_error_detail(&text);
        return Err(McpError::Other(format!(
            "mcp oauth: registration at {reg_url} returned HTTP {status}{detail}"
        )));
    }
    let v: Value = serde_json::from_str(&text).map_err(|e| {
        McpError::Other(format!("mcp oauth: registration at {reg_url} returned invalid JSON: {e}"))
    })?;
    let client_id = v
        .get("client_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            McpError::Other(format!(
                "mcp oauth: registration at {reg_url} returned no client_id"
            ))
        })?;
    Ok(ClientCreds {
        client_id: client_id.to_string(),
        client_secret: v
            .get("client_secret")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        source: "dcr".to_string(),
    })
}

/// `: <error> — <description>` from an OAuth error body, for error
/// messages. Only the protocol error fields are quoted — never a
/// token or code.
fn oauth_error_detail(body: &str) -> String {
    let Ok(v) = serde_json::from_str::<Value>(body) else {
        return String::new();
    };
    let err = v.get("error").and_then(Value::as_str).unwrap_or("");
    let desc = v
        .get("error_description")
        .and_then(Value::as_str)
        .unwrap_or("");
    match (err.is_empty(), desc.is_empty()) {
        (true, true) => String::new(),
        (false, true) => format!(": {err}"),
        (true, false) => format!(": {desc}"),
        (false, false) => format!(": {err} — {desc}"),
    }
}

// ---------------------------------------------------------------------
// Token endpoint (exchange + refresh)
// ---------------------------------------------------------------------

/// One token-endpoint success.
#[derive(Clone)]
pub struct TokenSet {
    pub access_token: String,
    pub refresh_token: Option<String>,
    /// Absolute expiry (unix seconds) when the AS stated one.
    pub expires_at: Option<i64>,
    pub scope: Option<String>,
}

impl std::fmt::Debug for TokenSet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TokenSet")
            .field("access_token", &"<redacted>")
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "<redacted>"),
            )
            .field("expires_at", &self.expires_at)
            .field("scope", &self.scope)
            .finish()
    }
}

/// Why a token call failed. `InvalidGrant` is distinguished because
/// it is the one failure with a defined recovery: drop the stored
/// tokens and ask the owner to reconnect (a revoked/expired grant
/// will never succeed again); everything else is transient or a
/// configuration error to surface as-is.
#[derive(Debug)]
pub enum TokenError {
    InvalidGrant(String),
    Other(McpError),
}

impl std::fmt::Display for TokenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TokenError::InvalidGrant(m) => write!(f, "{m}"),
            TokenError::Other(e) => write!(f, "{e}"),
        }
    }
}

impl From<TokenError> for McpError {
    fn from(e: TokenError) -> Self {
        match e {
            TokenError::InvalidGrant(m) => McpError::Other(m),
            TokenError::Other(e) => e,
        }
    }
}

async fn token_call(
    client: &reqwest::Client,
    token_endpoint: &str,
    creds: &ClientCreds,
    mut pairs: Vec<(&str, &str)>,
) -> Result<TokenSet, TokenError> {
    pairs.push(("client_id", &creds.client_id));
    if let Some(secret) = creds.client_secret.as_deref() {
        pairs.push(("client_secret", secret));
    }
    let resp = client
        .post(token_endpoint)
        .header("Accept", "application/json")
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(form_encode(&pairs))
        .send()
        .await
        .map_err(|e| {
            TokenError::Other(McpError::Other(format!(
                "mcp oauth: token call to {token_endpoint} failed: {e}"
            )))
        })?;
    let status = resp.status();
    let text = resp.text().await.map_err(|e| {
        TokenError::Other(McpError::Other(format!(
            "mcp oauth: token call to {token_endpoint} body failed: {e}"
        )))
    })?;
    let v: Value = serde_json::from_str(&text).map_err(|e| {
        TokenError::Other(McpError::Other(format!(
            "mcp oauth: token call to {token_endpoint} returned invalid JSON: {e}"
        )))
    })?;
    if !status.is_success() {
        let msg = format!(
            "mcp oauth: token call to {token_endpoint} returned HTTP {status}{}",
            oauth_error_detail(&text)
        );
        if v.get("error").and_then(Value::as_str) == Some("invalid_grant") {
            return Err(TokenError::InvalidGrant(msg));
        }
        return Err(TokenError::Other(McpError::Other(msg)));
    }
    parse_token_response(&v).ok_or_else(|| {
        TokenError::Other(McpError::Other(format!(
            "mcp oauth: token call to {token_endpoint} returned no access token"
        )))
    })
}

/// Parse a token response. Plain OAuth shape first; Slack's
/// user-token envelope (`{ok: true, authed_user: {…}}`) second —
/// the one vendor quirk among the catalog's hosted set.
fn parse_token_response(v: &Value) -> Option<TokenSet> {
    let plain = |o: &Value| -> Option<TokenSet> {
        let access = o.get("access_token")?.as_str()?;
        if access.is_empty() {
            return None;
        }
        Some(TokenSet {
            access_token: access.to_string(),
            refresh_token: o
                .get("refresh_token")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            expires_at: o
                .get("expires_in")
                .and_then(Value::as_i64)
                .map(|s| now_secs() + s),
            scope: o
                .get("scope")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
        })
    };
    if let Some(t) = plain(v) {
        return Some(t);
    }
    if v.get("ok").and_then(Value::as_bool) == Some(true) {
        if let Some(user) = v.get("authed_user") {
            return plain(user);
        }
    }
    None
}

/// Exchange an authorization code (with its PKCE verifier) for
/// tokens.
pub async fn exchange_code(
    client: &reqwest::Client,
    disc: &OAuthDiscovery,
    creds: &ClientCreds,
    code: &str,
    redirect_uri: &str,
    pkce: &Pkce,
) -> Result<TokenSet, TokenError> {
    token_call(
        client,
        &disc.token_endpoint,
        creds,
        vec![
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", redirect_uri),
            ("code_verifier", &pkce.verifier),
            ("resource", &disc.resource),
        ],
    )
    .await
}

/// Refresh. Rotation is the caller's store update: a new refresh
/// token in the response replaces the stored one, an absent one
/// keeps it (see [`OAuthStore::apply_token_set`]).
pub async fn refresh_tokens(
    client: &reqwest::Client,
    token_endpoint: &str,
    resource: &str,
    creds: &ClientCreds,
    refresh_token: &str,
) -> Result<TokenSet, TokenError> {
    token_call(
        client,
        token_endpoint,
        creds,
        vec![
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
            ("resource", resource),
        ],
    )
    .await
}

// ---------------------------------------------------------------------
// Token store — `$BOOM_HOME/mcp_oauth.json`
// ---------------------------------------------------------------------

/// One resource's OAuth state: the client identity (registered or
/// owner-supplied) and the current tokens. Keyed in the store by
/// `resource` (the MCP server URL — the RFC 8707 audience, the one
/// identity that survives a server rename in `mcp.json`).
#[derive(Clone, Serialize, Deserialize)]
pub struct OAuthRecord {
    pub resource: String,
    #[serde(default)]
    pub issuer: String,
    /// Cached at connect time so a refresh never needs a fresh
    /// discovery round first.
    #[serde(default)]
    pub token_endpoint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client: Option<ClientCreds>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub expires_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
}

impl std::fmt::Debug for OAuthRecord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OAuthRecord")
            .field("resource", &self.resource)
            .field("issuer", &self.issuer)
            .field("token_endpoint", &self.token_endpoint)
            .field("client", &self.client)
            .field(
                "access_token",
                &self.access_token.as_ref().map(|_| "<redacted>"),
            )
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "<redacted>"),
            )
            .field("expires_at", &self.expires_at)
            .field("scope", &self.scope)
            .finish()
    }
}

impl OAuthRecord {
    fn empty(resource: &str) -> Self {
        Self {
            resource: resource.to_string(),
            issuer: String::new(),
            token_endpoint: String::new(),
            client: None,
            access_token: None,
            refresh_token: None,
            expires_at: None,
            scope: None,
        }
    }

    /// Is the stored access token plausibly usable right now?
    /// (No stated expiry → assume usable; a wrong guess is caught
    /// by the connect attempt's 401 classification.)
    pub fn access_token_usable(&self) -> bool {
        if self.access_token.is_none() {
            return false;
        }
        match self.expires_at {
            Some(exp) => now_secs() < exp - EXPIRY_SKEW_SECS,
            None => true,
        }
    }
}

/// The per-server OAuth requirement the manager/UI act on, for a
/// server that is NOT currently connected via OAuth.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServerAuthState {
    /// No tokens yet; a Connect click runs the flow.
    NeedsConnect,
    /// Tokens existed but were rejected/revoked; the owner must
    /// sign in again.
    NeedsReconnect,
    /// The vendor offers no dynamic registration and no client
    /// credentials are stored; the owner must register an app with
    /// the vendor and paste its client credentials first.
    NeedsClient,
}

impl ServerAuthState {
    pub fn as_str(&self) -> &'static str {
        match self {
            ServerAuthState::NeedsConnect => "needs_connect",
            ServerAuthState::NeedsReconnect => "needs_reconnect",
            ServerAuthState::NeedsClient => "needs_client",
        }
    }
}

/// File-backed OAuth store. All mutations persist immediately
/// (atomic 0600), mirroring the manager's approvals discipline:
/// tokens must survive a restart, and a torn write must never
/// leave a half-valid file behind.
pub struct OAuthStore {
    path: PathBuf,
    records: RwLock<HashMap<String, OAuthRecord>>,
}

/// Store file path: `mcp_oauth.json` next to the MCP config (the
/// `mcp_approvals.json` precedent).
pub fn store_path_for(config_path: &Path) -> PathBuf {
    match config_path.parent() {
        Some(parent) => parent.join("mcp_oauth.json"),
        None => PathBuf::from("mcp_oauth.json"),
    }
}

impl OAuthStore {
    pub fn for_config_path(config_path: &Path) -> Self {
        Self::load(store_path_for(config_path))
    }

    /// Load (missing/corrupt → empty, never a panic: lost OAuth
    /// state only means hosted servers ask for a fresh Connect).
    pub fn load(path: PathBuf) -> Self {
        let records = match std::fs::read_to_string(&path) {
            Err(_) => HashMap::new(),
            Ok(text) => match serde_json::from_str::<HashMap<String, OAuthRecord>>(&text) {
                Ok(map) => map,
                Err(e) => {
                    eprintln!(
                        "mcp: warning: failed to parse {} as MCP OAuth store: {e} \
                         — starting with no OAuth connections",
                        path.display()
                    );
                    HashMap::new()
                }
            },
        };
        Self {
            path,
            records: RwLock::new(records),
        }
    }

    fn persist(&self, map: &HashMap<String, OAuthRecord>) -> Result<(), McpError> {
        let text = serde_json::to_string_pretty(map)
            .map_err(|e| McpError::Other(format!("mcp oauth: failed to encode store: {e}")))?;
        crate::client::atomic_write_0600(&self.path, &text)
    }

    fn mutate<T>(&self, f: impl FnOnce(&mut HashMap<String, OAuthRecord>) -> T) -> Result<T, McpError> {
        let mut map = self.records.write().expect("oauth store lock");
        let out = f(&mut map);
        self.persist(&map)?;
        Ok(out)
    }

    pub fn get(&self, resource: &str) -> Option<OAuthRecord> {
        self.records
            .read()
            .expect("oauth store lock")
            .get(resource)
            .cloned()
    }

    /// Record the client identity for a resource (from DCR or, via
    /// [`Self::set_owner_client`], from the owner), caching the
    /// discovery facts a later refresh needs.
    pub fn set_client(
        &self,
        resource: &str,
        issuer: &str,
        token_endpoint: &str,
        creds: ClientCreds,
    ) -> Result<(), McpError> {
        self.mutate(|map| {
            let rec = map
                .entry(resource.to_string())
                .or_insert_with(|| OAuthRecord::empty(resource));
            rec.issuer = issuer.to_string();
            rec.token_endpoint = token_endpoint.to_string();
            rec.client = Some(creds);
        })
    }

    /// Store owner-pasted client credentials before any discovery
    /// has run (endpoints are filled in by the next discovery).
    pub fn set_owner_client(
        &self,
        resource: &str,
        client_id: &str,
        client_secret: &str,
    ) -> Result<(), McpError> {
        let secret_opt: Option<String> =
            Some(client_secret.to_string()).filter(|s| !s.is_empty());
        self.mutate(|map| {
            let rec = map
                .entry(resource.to_string())
                .or_insert_with(|| OAuthRecord::empty(resource));
            rec.client = Some(ClientCreds {
                client_id: client_id.to_string(),
                client_secret: secret_opt,
                source: "owner".to_string(),
            });
        })
    }

    /// Apply a token-endpoint success. Refresh rotation honored:
    /// a new refresh token replaces the stored one; an absent one
    /// keeps the stored one (several ASes rotate only sometimes).
    pub fn apply_token_set(
        &self,
        resource: &str,
        issuer: &str,
        token_endpoint: &str,
        set: &TokenSet,
    ) -> Result<(), McpError> {
        self.mutate(|map| {
            let rec = map
                .entry(resource.to_string())
                .or_insert_with(|| OAuthRecord::empty(resource));
            if !issuer.is_empty() {
                rec.issuer = issuer.to_string();
            }
            if !token_endpoint.is_empty() {
                rec.token_endpoint = token_endpoint.to_string();
            }
            rec.access_token = Some(set.access_token.clone());
            if set.refresh_token.is_some() {
                rec.refresh_token = set.refresh_token.clone();
            }
            rec.expires_at = set.expires_at;
            if set.scope.is_some() {
                rec.scope = set.scope.clone();
            }
        })
    }

    /// Drop the tokens but keep the client registration (the
    /// `invalid_grant` recovery: the grant is dead, the client is
    /// still registered).
    pub fn clear_tokens(&self, resource: &str) -> Result<(), McpError> {
        self.mutate(|map| {
            if let Some(rec) = map.get_mut(resource) {
                rec.access_token = None;
                rec.refresh_token = None;
                rec.expires_at = None;
            }
        })
    }

    pub fn remove(&self, resource: &str) -> Result<(), McpError> {
        self.mutate(|map| {
            map.remove(resource);
        })
    }
}

// ---------------------------------------------------------------------
// Tests — a mock authorization server + resource on raw TCP,
//         following client.rs's mock-HTTP fixture pattern.
// ---------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    use std::sync::Arc;

    fn test_client() -> reqwest::Client {
        reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(10))
            .build()
            .expect("client")
    }

    #[test]
    fn pkce_matches_rfc7636_appendix_b() {
        assert_eq!(
            pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn parses_resource_metadata_from_www_authenticate() {
        let h = r#"Bearer realm="OAuth", resource_metadata="https://mcp.example.com/.well-known/oauth-protected-resource/mcp", scope="default""#;
        assert_eq!(
            parse_resource_metadata_url(h).as_deref(),
            Some("https://mcp.example.com/.well-known/oauth-protected-resource/mcp")
        );
        assert_eq!(parse_resource_metadata_url("Bearer"), None);
        assert_eq!(parse_resource_metadata_url(""), None);
    }

    #[test]
    fn slack_envelope_unwraps() {
        let v = json!({
            "ok": true,
            "authed_user": {"access_token": "xoxp-1", "refresh_token": "xoxe-2", "expires_in": 43200}
        });
        let t = parse_token_response(&v).expect("slack shape parses");
        assert_eq!(t.access_token, "xoxp-1");
        assert_eq!(t.refresh_token.as_deref(), Some("xoxe-2"));
        let plain = json!({"access_token": "at", "token_type": "Bearer"});
        assert_eq!(parse_token_response(&plain).unwrap().access_token, "at");
        assert!(parse_token_response(&json!({"ok": false})).is_none());
    }

    // --- Mock AS + resource ----------------------------------------

    #[derive(Default, Clone)]
    struct MockBehavior {
        confidential_dcr: bool,
        no_dcr: bool,
    }

    struct MockAs {
        base: String,
        requests: Arc<std::sync::Mutex<Vec<(String, String, String)>>>,
        register_hits: Arc<AtomicUsize>,
        _handle: tokio::task::JoinHandle<()>,
    }

    fn form_get<'a>(body: &'a str, key: &str) -> Option<&'a str> {
        body.split('&').find_map(|pair| {
            let (k, v) = pair.split_once('=')?;
            if k == key {
                Some(v)
            } else {
                None
            }
        })
    }

    fn pct_decode(s: &str) -> String {
        // The test client form-encodes with the same urlencode the
        // module ships; values used here are URL-safe already, so a
        // minimal %XX decode suffices.
        let bytes = s.as_bytes();
        let mut out = Vec::new();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%' && i + 2 < bytes.len() {
                if let Ok(b) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                    out.push(b);
                    i += 3;
                    continue;
                }
            }
            out.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
            i += 1;
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    async fn start_mock_as(behavior: MockBehavior) -> MockAs {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock as");
        let addr = listener.local_addr().expect("addr");
        let base = format!("http://{addr}");
        let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
        let register_hits = Arc::new(AtomicUsize::new(0));
        let (reqs2, hits2, base2) = (requests.clone(), register_hits.clone(), base.clone());
        let handle = tokio::spawn(async move {
            loop {
                let (mut sock, _) = match listener.accept().await {
                    Ok(p) => p,
                    Err(_) => break,
                };
                let mut raw: Vec<u8> = Vec::new();
                let mut buf = vec![0u8; 8192];
                let header_end = loop {
                    match sock.read(&mut buf).await {
                        Ok(0) | Err(_) => break None,
                        Ok(n) => {
                            raw.extend_from_slice(&buf[..n]);
                            if let Some(p) =
                                raw.windows(4).position(|w| w == b"\r\n\r\n").map(|p| p + 4)
                            {
                                break Some(p);
                            }
                        }
                    }
                };
                let Some(hend) = header_end else { continue };
                let head = String::from_utf8_lossy(&raw[..hend]).into_owned();
                let content_len = head
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.trim()
                            .eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                while raw.len() < hend + content_len {
                    match sock.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => raw.extend_from_slice(&buf[..n]),
                    }
                }
                let first = head.lines().next().unwrap_or("").to_string();
                let mut parts = first.split_whitespace();
                let method = parts.next().unwrap_or("").to_string();
                let path = parts.next().unwrap_or("").to_string();
                let body = String::from_utf8_lossy(&raw[hend..]).into_owned();
                reqs2
                    .lock()
                    .unwrap()
                    .push((method.clone(), path.clone(), body.clone()));

                let (status, extra, payload): (u16, String, Value) = match (method.as_str(), path.as_str()) {
                    ("POST", "/mcp") => (
                        401,
                        format!(
                            "WWW-Authenticate: Bearer resource_metadata=\"{base2}/.well-known/oauth-protected-resource/mcp\"\r\n"
                        ),
                        json!({"error": "unauthorized"}),
                    ),
                    ("GET", "/.well-known/oauth-protected-resource/mcp") => (
                        200,
                        String::new(),
                        json!({
                            "resource": format!("{base2}/mcp"),
                            "authorization_servers": [base2],
                            "scopes_supported": ["read", "write"],
                            "bearer_methods_supported": ["header"]
                        }),
                    ),
                    ("GET", "/.well-known/oauth-authorization-server") => {
                        let mut meta = json!({
                            "issuer": base2,
                            "authorization_endpoint": format!("{base2}/authorize"),
                            "token_endpoint": format!("{base2}/token"),
                            "code_challenge_methods_supported": ["S256"],
                            "token_endpoint_auth_methods_supported":
                                if behavior.confidential_dcr {
                                    json!(["client_secret_basic", "client_secret_post"])
                                } else {
                                    json!(["none", "client_secret_post"])
                                },
                            "grant_types_supported": ["authorization_code", "refresh_token"],
                            "resource_parameter_supported": true
                        });
                        if !behavior.no_dcr {
                            meta["registration_endpoint"] = json!(format!("{base2}/register"));
                        }
                        (200, String::new(), meta)
                    }
                    ("POST", "/register") => {
                        hits2.fetch_add(1, SeqCst);
                        if behavior.confidential_dcr {
                            (
                                201,
                                String::new(),
                                json!({"client_id": "conf-client", "client_secret": "conf-secret"}),
                            )
                        } else {
                            (201, String::new(), json!({"client_id": "pub-client"}))
                        }
                    }
                    ("POST", "/token") => {
                        let grant = form_get(&body, "grant_type").unwrap_or("");
                        match grant {
                            "authorization_code" => {
                                let code = form_get(&body, "code").map(pct_decode).unwrap_or_default();
                                let verifier = form_get(&body, "code_verifier").map(pct_decode).unwrap_or_default();
                                if code == "good-code" && !verifier.is_empty() {
                                    (
                                        200,
                                        String::new(),
                                        json!({"access_token": "at-1", "refresh_token": "rt-1", "expires_in": 3600, "token_type": "Bearer"}),
                                    )
                                } else {
                                    (400, String::new(), json!({"error": "invalid_grant", "error_description": "bad code or verifier"}))
                                }
                            }
                            "refresh_token" => {
                                let rt = form_get(&body, "refresh_token").map(pct_decode).unwrap_or_default();
                                match rt.as_str() {
                                    "rt-1" => (
                                        200,
                                        String::new(),
                                        json!({"access_token": "at-2", "refresh_token": "rt-2", "expires_in": 3600}),
                                    ),
                                    "rt-2" => (
                                        200,
                                        String::new(),
                                        json!({"access_token": "at-3", "expires_in": 3600}),
                                    ),
                                    _ => (
                                        400,
                                        String::new(),
                                        json!({"error": "invalid_grant", "error_description": "refresh token revoked"}),
                                    ),
                                }
                            }
                            _ => (400, String::new(), json!({"error": "unsupported_grant_type"})),
                        }
                    }
                    _ => (404, String::new(), json!({"error": "not_found"})),
                };
                let body_text = payload.to_string();
                let reason = match status {
                    200 => "OK",
                    201 => "Created",
                    400 => "Bad Request",
                    401 => "Unauthorized",
                    _ => "Not Found",
                };
                let resp = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body_text}",
                    body_text.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });
        MockAs {
            base,
            requests,
            register_hits,
            _handle: handle,
        }
    }

    #[tokio::test]
    async fn discovery_walks_the_full_chain() {
        let mock = start_mock_as(MockBehavior::default()).await;
        let disc = discover(&test_client(), &format!("{}/mcp", mock.base))
            .await
            .expect("discovery succeeds");
        assert_eq!(disc.resource, format!("{}/mcp", mock.base));
        assert_eq!(disc.issuer, mock.base);
        assert_eq!(disc.authorization_endpoint, format!("{}/authorize", mock.base));
        assert_eq!(disc.token_endpoint, format!("{}/token", mock.base));
        assert_eq!(
            disc.registration_endpoint.as_deref(),
            Some(format!("{}/register", mock.base).as_str())
        );
        assert_eq!(disc.scopes, vec!["read".to_string(), "write".to_string()]);
        assert!(disc.resource_parameter_supported);
    }

    #[tokio::test]
    async fn register_public_and_confidential() {
        let mock = start_mock_as(MockBehavior::default()).await;
        let client = test_client();
        let disc = discover(&client, &format!("{}/mcp", mock.base)).await.unwrap();
        let creds = register_client(&client, &disc, "http://127.0.0.1:18080/api/mcp/oauth/callback")
            .await
            .expect("public registration");
        assert_eq!(creds.client_id, "pub-client");
        assert!(creds.client_secret.is_none());
        assert_eq!(creds.source, "dcr");

        let mock2 = start_mock_as(MockBehavior {
            confidential_dcr: true,
            no_dcr: false,
        })
        .await;
        let disc2 = discover(&client, &format!("{}/mcp", mock2.base)).await.unwrap();
        let creds2 = register_client(&client, &disc2, "http://127.0.0.1:18080/api/mcp/oauth/callback")
            .await
            .expect("confidential registration");
        assert_eq!(creds2.client_id, "conf-client");
        assert_eq!(creds2.client_secret.as_deref(), Some("conf-secret"));
        // The registration request must have asked for the
        // confidential auth method.
        let reqs = mock2.requests.lock().unwrap();
        let reg = reqs
            .iter()
            .find(|(_, p, _)| p == "/register")
            .expect("register request recorded");
        assert!(
            reg.2.contains("client_secret_post"),
            "registration body: {}",
            reg.2
        );
    }

    #[tokio::test]
    async fn authorize_url_carries_the_spec_parameters() {
        let mock = start_mock_as(MockBehavior::default()).await;
        let disc = discover(&test_client(), &format!("{}/mcp", mock.base))
            .await
            .unwrap();
        let pkce = generate_pkce().expect("pkce");
        let url = build_authorize_url(
            &disc,
            "pub-client",
            "http://127.0.0.1:18080/api/mcp/oauth/callback",
            "state-123",
            &pkce,
        );
        assert!(url.starts_with(&format!("{}/authorize?", mock.base)), "{url}");
        assert!(url.contains("response_type=code"));
        assert!(url.contains("client_id=pub-client"));
        assert!(url.contains("code_challenge_method=S256"));
        assert!(url.contains(&format!("code_challenge={}", pkce.challenge)));
        assert!(url.contains("state=state-123"));
        assert!(
            url.contains(&format!(
                "resource={}",
                urlencode(&format!("{}/mcp", mock.base))
            )),
            "{url}"
        );
        assert!(url.contains("scope=read%20write"), "{url}");
    }

    #[tokio::test]
    async fn exchange_then_refresh_with_rotation() {
        let mock = start_mock_as(MockBehavior::default()).await;
        let client = test_client();
        let disc = discover(&client, &format!("{}/mcp", mock.base)).await.unwrap();
        let creds = ClientCreds {
            client_id: "pub-client".to_string(),
            client_secret: None,
            source: "dcr".to_string(),
        };
        let pkce = generate_pkce().unwrap();
        let set = exchange_code(
            &client,
            &disc,
            &creds,
            "good-code",
            "http://127.0.0.1:18080/api/mcp/oauth/callback",
            &pkce,
        )
        .await
        .expect("exchange succeeds");
        assert_eq!(set.access_token, "at-1");
        assert_eq!(set.refresh_token.as_deref(), Some("rt-1"));
        assert!(set.expires_at.is_some());

        let dir = tempfile::tempdir().expect("tempdir");
        let store = OAuthStore::load(dir.path().join("mcp_oauth.json"));
        store
            .apply_token_set(&disc.resource, &disc.issuer, &disc.token_endpoint, &set)
            .unwrap();
        let rec = store.get(&disc.resource).expect("record");
        assert_eq!(rec.access_token.as_deref(), Some("at-1"));

        // Rotation: rt-1 → at-2 + rt-2, and the store must hold rt-2.
        let set2 = refresh_tokens(&client, &disc.token_endpoint, &disc.resource, &creds, "rt-1")
            .await
            .expect("refresh succeeds");
        assert_eq!(set2.refresh_token.as_deref(), Some("rt-2"));
        store
            .apply_token_set(&disc.resource, &disc.issuer, &disc.token_endpoint, &set2)
            .unwrap();
        assert_eq!(
            store.get(&disc.resource).unwrap().refresh_token.as_deref(),
            Some("rt-2")
        );

        // No rotation: rt-2 → at-3 with NO new refresh token; the
        // stored rt-2 must survive.
        let set3 = refresh_tokens(&client, &disc.token_endpoint, &disc.resource, &creds, "rt-2")
            .await
            .expect("second refresh succeeds");
        assert!(set3.refresh_token.is_none());
        store
            .apply_token_set(&disc.resource, &disc.issuer, &disc.token_endpoint, &set3)
            .unwrap();
        let rec = store.get(&disc.resource).unwrap();
        assert_eq!(rec.access_token.as_deref(), Some("at-3"));
        assert_eq!(rec.refresh_token.as_deref(), Some("rt-2"));

        // Revoked grant → InvalidGrant, distinctly.
        let err = refresh_tokens(&client, &disc.token_endpoint, &disc.resource, &creds, "rt-gone")
            .await
            .expect_err("revoked refresh must fail");
        assert!(
            matches!(err, TokenError::InvalidGrant(_)),
            "expected InvalidGrant, got {err}"
        );
    }

    #[tokio::test]
    async fn discovery_without_dcr_reports_none() {
        let mock = start_mock_as(MockBehavior {
            confidential_dcr: false,
            no_dcr: true,
        })
        .await;
        let disc = discover(&test_client(), &format!("{}/mcp", mock.base))
            .await
            .expect("discovery still succeeds");
        assert!(disc.registration_endpoint.is_none());
    }

    #[test]
    fn store_round_trip_redaction_and_mode() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("mcp_oauth.json");
        let store = OAuthStore::load(path.clone());
        store
            .set_client(
                "https://mcp.example.com/mcp",
                "https://as.example.com",
                "https://as.example.com/token",
                ClientCreds {
                    client_id: "cid".to_string(),
                    client_secret: Some("shh-secret".to_string()),
                    source: "dcr".to_string(),
                },
            )
            .unwrap();
        store
            .apply_token_set(
                "https://mcp.example.com/mcp",
                "https://as.example.com",
                "https://as.example.com/token",
                &TokenSet {
                    access_token: "atok-value".to_string(),
                    refresh_token: Some("rtok-value".to_string()),
                    expires_at: Some(now_secs() + 3600),
                    scope: None,
                },
            )
            .unwrap();

        let reloaded = OAuthStore::load(path.clone());
        let rec = reloaded.get("https://mcp.example.com/mcp").expect("record");
        assert_eq!(rec.access_token.as_deref(), Some("atok-value"));
        assert!(rec.access_token_usable());

        // Debug must never carry a secret value.
        let dbg = format!("{rec:?}");
        for secret in ["atok-value", "rtok-value", "shh-secret"] {
            assert!(!dbg.contains(secret), "Debug leaked {secret}: {dbg}");
        }
        // Nor may the word appear in the file as anything but the
        // values themselves (sanity: the file DOES hold them — it is
        // the store — under 0600).
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "oauth store must be 0600");
        }

        // clear_tokens keeps the client, drops the grant.
        store.clear_tokens("https://mcp.example.com/mcp").unwrap();
        let rec = store.get("https://mcp.example.com/mcp").unwrap();
        assert!(rec.access_token.is_none());
        assert!(rec.client.is_some());
    }
}
