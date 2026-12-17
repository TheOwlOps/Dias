//! Per-install API token + request authentication for the Axum server.
//!
//! ## Threat model
//!
//! The server binds to `127.0.0.1` only, but a loopback bind is **not**
//! authentication: any website the user visits can make the *browser* issue
//! requests to `http://127.0.0.1:18080` (classic CSRF / "local API" attack).
//! Before this module, CORS allowed every `http(s)://` origin and no route
//! required credentials, so a hostile page could `fetch()` `/api/tools/run`
//! and execute `shell_run` — remote code execution.
//!
//! Defense in depth, three layers:
//!
//! 1. **Token auth.** Every `/api/*` request must carry
//!    `Authorization: Bearer <token>` or `X-Dias-Token: <token>`, where
//!    `<token>` is a random 256-bit secret generated once per install and
//!    stored at `$DIAS_HOME/.api_token` (0600, atomic write).
//! 2. **Global token gate (auth-tighten, 2026-11-04).** Every
//!    `/api/*` route that is not explicitly exempt (below) is an
//!    **owner route** and requires a valid token *regardless of
//!    `Origin`*: no-Origin requests and forged/trusted-Origin
//!    requests alike get `401 {\"error\": \"unauthorized\"}` with no
//!    state change. The earlier posture — a trusted-origin /
//!    no-Origin bypass for most routes — assumed any local process
//!    able to forge `Origin` already runs as this user and could
//!    read the token file anyway. That assumption fails for Dias's
//!    own bot turns: a bot can `shell_run` -> `curl 127.0.0.1:18080`
//!    (a local principal by construction) yet must not be able to
//!    rewrite provider keys, admission allowlists, approvals,
//!    tickets, MCP config, or any other owner state. History: Phase A
//!    carved `POST /api/tools/run` out of the bypass (secret-egress
//!    F1 — a forged trusted Origin read the raw stores through it),
//!    and IDEA 2 review F1 carved the admission-config writes out
//!    the same way (a bot proved live it could loosen its own
//!    sender allowlist). This change generalizes both carve-outs to
//!    the whole owner surface; those routes keep working
//!    identically (token-mandatory), now as a special case of the
//!    global rule instead of exceptions to a bypass. The desktop
//!    attaches the token on every core call (Tauri `api_token`
//!    command in the app; `VITE_DIAS_API_TOKEN` / localStorage in
//!    the vite rig — see `dias-desktop/src/lib/api.ts::getApiToken`
//!    and `apiAuthHeaders`). Trusted origins now matter only for
//!    CORS (layer 3), never for auth.
//!
//!    **Scoped query-token exception.** Two owner GETs are consumed
//!    by browser primitives that cannot set headers: the bot-browser
//!    live view (`GET /api/browser/view`, an `EventSource`) and
//!    report pages (`GET /api/pages/{slug}`, a sandboxed iframe).
//!    For exactly those two GET shapes the token is also accepted
//!    as a `?token=` query parameter; every other route ignores
//!    query-string tokens. The server binds loopback only, and the
//!    vite rig already keeps this token in web storage, so the
//!    marginal exposure is the URL itself (history/logs on this
//!    machine only).
//!
//!    **Fail-closed.** An empty configured token authorizes
//!    nothing: the middleware denies every owner route when the
//!    token it was built with is empty (an empty presented token is
//!    never compared equal to an empty stored one). At startup a
//!    token file that cannot be persisted yields an ephemeral
//!    *unknown* token (see `super::router`): owner routes then deny
//!    everyone, the desktop included, rather than serving
//!    unauthenticated. A missing file is not an error — a fresh
//!    token is generated and persisted 0600 on first run.
//!
//! 3. **CORS allowlist** ([`is_trusted_origin`]) + **Content-Type enforcement**
//!    in [`super::JsonBody`]: `fetch(mode: "no-cors")` from a hostile page
//!    cannot set `Content-Type: application/json` (the browser downgrades it
//!    to `text/plain`), so non-JSON content types are rejected with 415.
//!
//! ### Deliberate exemptions (no token required)
//!
//! * `/api/health` + `/api/version`: liveness/version probes the
//!   desktop shell (incl. the Tauri raw-TCP adopt check) must reach
//!   before it has a token hand-off; the payload is status/version
//!   strings only — no owner data, no secrets.
//! * OAuth callbacks (`/api/connectors/{id}/oauth/callback`,
//!   `/api/channels/{id}/oauth/callback`,
//!   `/api/oauth/{provider}/callback`,
//!   `/api/providers/antigravity/callback`,
//!   `/api/mcp/oauth/callback`): the *user's browser* is
//!   redirected here by Google/Facebook and cannot attach a custom
//!   header; the provider `code`/`state` pair is the credential and
//!   is verified by the handler.
//! * Webhook ingress (`/api/channels/{messenger,whatsapp,line,zalo,
//!   feishu}/webhook`): called by external platforms that know
//!   nothing of our token. Each carries its OWN platform auth,
//!   verified by the handler on the raw body before anything is
//!   queued (Meta verify-token handshake + `X-Hub-Signature-256`
//!   HMAC, LINE `X-Line-Signature` HMAC, Zalo `X-ZEvent-Signature`,
//!   Feishu signature + verification token, fail-closed). Note the
//!   neighbouring owner route `POST
//!   /api/channels/{id}/webhook/verify-token` (sets the Meta verify
//!   token) is NOT ingress and is token-gated like every owner
//!   route.
//! * Routine webhooks (`POST /api/routines/webhook/{token}`): the
//!   per-job secret (sha256-hashed, constant-time compared in the
//!   handler) is the credential, like platform webhooks.
//! * `OPTIONS` preflight requests: answered by the CORS layer before auth.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use axum::{
    extract::{Request, State},
    http::{header, HeaderValue, Method, StatusCode},
    middleware::Next,
    response::Response,
};

use super::{state, ApiError};

/// Token file name inside `$DIAS_HOME`.
pub(crate) const API_TOKEN_FILE: &str = ".api_token";
/// 256-bit tokens.
const TOKEN_BYTES: usize = 32;

/// Path of the per-install API token for a given home directory.
pub(crate) fn api_token_path_in(dir: &Path) -> PathBuf {
    dir.join(API_TOKEN_FILE)
}

/// A token value is usable when it looks like something we generated:
/// long enough to be unguessable, no whitespace/control characters.
fn token_value_valid(token: &str) -> bool {
    let t = token.trim();
    !t.is_empty()
        && t.len() >= 32
        && t.len() <= 512
        && t.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Generate a fresh 256-bit token, hex-encoded (64 chars).
pub(crate) fn generate_token() -> Result<String, String> {
    let mut buf = [0u8; TOKEN_BYTES];
    getrandom::getrandom(&mut buf).map_err(|e| format!("getrandom failed: {e}"))?;
    let mut out = String::with_capacity(TOKEN_BYTES * 2);
    for b in buf {
        out.push(char::from_digit((b >> 4) as u32, 16).unwrap_or('0'));
        out.push(char::from_digit((b & 0xf) as u32, 16).unwrap_or('0'));
    }
    Ok(out)
}

/// Load the per-install API token from `$DIAS_HOME/.api_token`, generating
/// and persisting (0600, atomic write) a fresh 256-bit token on first run.
///
/// A present-but-corrupt file (empty, wrong shape — e.g. truncated by a
/// crash) is treated like a missing file: a new token is generated and
/// overwrites it, so the server never fails closed *without* auth — the old
/// (unknown) value simply stops working.
pub(crate) fn load_or_create_api_token_in(dir: &Path) -> Result<String, String> {
    let path = api_token_path_in(dir);
    if let Ok(raw) = std::fs::read_to_string(&path) {
        let token = raw.trim();
        if token_value_valid(token) {
            return Ok(token.to_string());
        }
        eprintln!("[dias-core] {API_TOKEN_FILE} exists but is not a valid token; regenerating");
    }
    let token = generate_token()?;
    state::atomic_write_secret(dir, API_TOKEN_FILE, &token)
        .map_err(|e| format!("cannot persist {API_TOKEN_FILE}: {e}"))?;
    eprintln!(
        "[dias-core] generated new per-install API token at {}",
        path.display()
    );
    Ok(token)
}

/// [`load_or_create_api_token_in`] against the real `$DIAS_HOME`.
pub(crate) fn load_or_create_api_token() -> Result<String, String> {
    load_or_create_api_token_in(&state::dias_home_dir())
}

// ---------------------------------------------------------------------------
// Trusted origins (shared by the CORS layer and the auth bypass).
// ---------------------------------------------------------------------------

/// True when `Origin` proves the request came from the Dias desktop shell or
/// local dev tooling — and therefore could *not* have been forged by a remote
/// hostile page (browsers stamp the true document origin; `Origin` is a
/// forbidden header for `fetch`/XHR).
///
/// Strict host matching: `https://tauri.localhost.evil.com` must NOT match
/// (subdomain smuggling), so origins are parsed instead of prefix-matched.
pub(crate) fn is_trusted_origin(origin: &HeaderValue) -> bool {
    let s = match origin.to_str() {
        Ok(s) => s,
        Err(_) => return false,
    };
    // Custom scheme: only the desktop shell itself can own `tauri://` origins.
    if s.starts_with("tauri://") {
        return true;
    }
    // Tauri v2 WebView2 may send http://tauri.localhost (not https).
    // Match the exact host, not subdomains like tauri.localhost.evil.com.
    if s == "http://tauri.localhost"
        || s.starts_with("http://tauri.localhost:")
        || s.starts_with("http://tauri.localhost/")
    {
        return true;
    }
    let (scheme, rest) = match s.split_once("://") {
        Some(parts) => parts,
        None => return false,
    };
    // Strip path, userinfo, and port; compare the bare host.
    let authority = rest.split('/').next().unwrap_or("");
    let host = authority
        .rsplit('@')
        .next()
        .unwrap_or("")
        .split(':')
        .next()
        .unwrap_or("");
    let host = host.strip_suffix('.').unwrap_or(host); // tolerate trailing dot
    matches!(
        (scheme, host),
        ("http", "localhost")
            | ("http", "127.0.0.1")
            | ("https", "tauri.localhost")
            | ("http", "tauri.localhost")
            | ("tauri", "localhost")
    )
}

// ---------------------------------------------------------------------------
// Auth-exempt paths.
// ---------------------------------------------------------------------------

/// Paths that never require the API token: browser-driven OAuth callbacks
/// (the user's browser is redirected here by the provider and cannot send a
/// custom header) and platform webhook ingress (verified by signature
/// elsewhere, not by our token).
pub(crate) fn auth_exempt_path(path: &str) -> bool {
    let mut segs = path.split('/').filter(|s| !s.is_empty());
    match (
        segs.next(),
        segs.next(),
        segs.next(),
        segs.next(),
        segs.next(),
    ) {
        // Health/version must be reachable without a token so the desktop
        // shell can detect a running backend and adopt it.
        (Some("api"), Some("health"), None, None, None) => true,
        (Some("api"), Some("version"), None, None, None) => true,
        (Some("api"), Some("connectors"), Some(_), Some("oauth"), Some("callback")) => {
            segs.next().is_none()
        }
        (Some("api"), Some("channels"), Some(_), Some("oauth"), Some("callback")) => {
            segs.next().is_none()
        }
        // Provider OAuth callbacks (Google redirects here, not the Tauri app).
        (Some("api"), Some("oauth"), Some(_), Some("callback"), None) => true,
        // MCP OAuth callback: the vendor redirects the owner's
        // browser here with only `code` + the single-use `state`
        // (validated in the handler) — exactly four segments;
        // /api/mcp/oauth/url and /api/mcp/oauth/client stay gated.
        (Some("api"), Some("mcp"), Some("oauth"), Some("callback"), None) => true,
        (Some("api"), Some("providers"), Some("antigravity"), Some("callback"), None) => true,
        // …/webhook (verify GET + receive POST) — exactly four
        // segments. The owner route …/webhook/verify-token (five
        // segments, sets the Meta verify token) must NOT match:
        // it is token-gated like every other owner route.
        (Some("api"), Some("channels"), Some(_), Some("webhook"), None) => true,
        // Routine webhooks: POST /api/routines/webhook/{token} — the
        // per-job secret (hashed, constant-time compared in the
        // handler) is the credential, like platform webhooks.
        (Some("api"), Some("routines"), Some("webhook"), Some(_), None) => true,
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Middleware.
// ---------------------------------------------------------------------------

/// Constant-time token comparison (length is public — all our tokens are
/// 64 hex chars — so only the bytes are compared in constant time).
pub(crate) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Owner GET shapes consumed by browser primitives that cannot set
/// headers (`EventSource`, sandboxed iframe): for exactly these,
/// the API token is also accepted as a `?token=` query parameter
/// (see the module doc). Every other route ignores query tokens.
pub(crate) fn query_token_path(path: &str, method: &Method) -> bool {
    if *method != Method::GET {
        return false;
    }
    if path == "/api/browser/view" || path == "/api/desktop/stream" {
        return true;
    }
    let segs: Vec<&str> = path.split('/').filter(|x| !x.is_empty()).collect();
    matches!(segs.as_slice(), ["api", "pages", _])
}

fn bearer_token(req: &Request) -> Option<&str> {
    req.headers()
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()
        .and_then(|v| {
            let (scheme, token) = v.split_once(char::is_whitespace)?;
            if scheme.eq_ignore_ascii_case("bearer") {
                Some(token.trim())
            } else {
                None
            }
        })
        .filter(|t| !t.is_empty())
}

fn header_token(req: &Request) -> Option<&str> {
    req.headers()
        .get("X-Dias-Token")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|t| !t.is_empty())
}

/// The `?token=` query parameter, honored only on
/// [`query_token_path`] shapes. Tokens are hex / `-` / `_`, so no
/// percent-decoding is needed to compare faithfully.
fn query_token(req: &Request) -> Option<&str> {
    if !query_token_path(req.uri().path(), req.method()) {
        return None;
    }
    req.uri().query()?.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        (k == "token" && !v.is_empty()).then_some(v)
    })
}

/// Axum middleware enforcing the per-install API token on `/api/*`.
///
/// Global gate (see the module doc): every non-exempt `/api/*`
/// route requires a valid token — `Authorization: Bearer <token>`,
/// `X-Dias-Token: <token>`, or (only on the two header-less GET
/// shapes) `?token=` — regardless of `Origin`. Failures answer
/// `401 {"error": "unauthorized"}` and the handler never runs, so
/// no state changes. Fail-closed: an empty configured token
/// authorizes nothing.
pub(crate) async fn api_auth_middleware(
    State(token): State<Arc<String>>,
    req: Request,
    next: Next,
) -> Result<Response, ApiError> {
    let path = req.uri().path().to_string();

    // Only /api/* is ours to guard (the fallback 404 is harmless anyway).
    if !path.starts_with("/api/") {
        return Ok(next.run(req).await);
    }
    // Preflight is answered by the CORS layer; OAuth callbacks and
    // platform/routine webhooks cannot carry our token by
    // construction and carry their own credentials (module doc).
    if req.method() == Method::OPTIONS || auth_exempt_path(&path) {
        return Ok(next.run(req).await);
    }
    // Fail closed: an empty stored token is a broken install, not
    // an open door — never let an absent/empty presented token
    // compare equal to it.
    if token.is_empty() {
        return Err(ApiError::new(StatusCode::UNAUTHORIZED, "unauthorized"));
    }
    let authorized = bearer_token(&req)
        .map(|t| constant_time_eq(t.as_bytes(), token.as_bytes()))
        .unwrap_or(false)
        || header_token(&req)
            .map(|t| constant_time_eq(t.as_bytes(), token.as_bytes()))
            .unwrap_or(false)
        || query_token(&req)
            .map(|t| constant_time_eq(t.as_bytes(), token.as_bytes()))
            .unwrap_or(false);
    if !authorized {
        return Err(ApiError::new(StatusCode::UNAUTHORIZED, "unauthorized"));
    }
    Ok(next.run(req).await)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_roundtrip_persists_and_reloads() {
        let dir = tempfile::tempdir().unwrap();
        let t1 = load_or_create_api_token_in(dir.path()).unwrap();
        assert_eq!(t1.len(), 64, "256-bit token hex-encoded");
        assert!(t1.bytes().all(|b| b.is_ascii_hexdigit()));
        // File exists, owner-only.
        let path = api_token_path_in(dir.path());
        assert!(path.is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, ".api_token must be 0600, got {mode:o}");
        }
        // Second load returns the SAME token (no regeneration).
        let t2 = load_or_create_api_token_in(dir.path()).unwrap();
        assert_eq!(t1, t2);
    }

    #[test]
    fn token_regenerates_when_file_is_corrupt() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(api_token_path_in(dir.path()), "garbage!!\n").unwrap();
        let t = load_or_create_api_token_in(dir.path()).unwrap();
        assert_eq!(t.len(), 64);
        assert!(token_value_valid(&t));
        // The corrupt value was replaced on disk.
        let on_disk = std::fs::read_to_string(api_token_path_in(dir.path())).unwrap();
        assert_eq!(on_disk.trim(), t);
    }

    #[test]
    fn token_values_are_unique() {
        let d1 = tempfile::tempdir().unwrap();
        let d2 = tempfile::tempdir().unwrap();
        let t1 = load_or_create_api_token_in(d1.path()).unwrap();
        let t2 = load_or_create_api_token_in(d2.path()).unwrap();
        assert_ne!(t1, t2, "two installs must not share a token");
    }

    #[test]
    fn trusted_origin_allowlist() {
        let allow = [
            "tauri://localhost",
            "tauri://anything.local",
            "https://tauri.localhost",
            "https://tauri.localhost:443",
            "http://tauri.localhost",
            "http://tauri.localhost:1420",
            "http://localhost:5173",
            "http://localhost:18080",
            "http://127.0.0.1:18080",
            "http://127.0.0.1",
        ];
        for o in allow {
            assert!(
                is_trusted_origin(&HeaderValue::from_str(o).unwrap()),
                "should trust {o}"
            );
        }
        let deny = [
            "https://evil.com",
            "http://evil.com:8080",
            // Subdomain smuggling attempts:
            "https://tauri.localhost.evil.com",
            "http://localhost.evil.com",
            "http://127.0.0.1.evil.com",
            "https://localhost",
            "null",
            "",
            "not-a-url",
        ];
        for o in deny {
            assert!(
                !is_trusted_origin(&HeaderValue::from_str(o).unwrap()),
                "should NOT trust {o}"
            );
        }
    }

    #[test]
    fn exempt_paths_cover_oauth_callbacks_and_webhooks_only() {
        let open = [
            "/api/health",
            "/api/version",
            "/api/connectors/gmail/oauth/callback",
            "/api/connectors/github/oauth/callback",
            "/api/channels/messenger/oauth/callback",
            "/api/channels/messenger/webhook",
            "/api/channels/whatsapp/webhook",
            "/api/channels/line/webhook",
            "/api/channels/zalo/webhook",
            "/api/routines/webhook/abc123",
            "/api/mcp/oauth/callback",
        ];
        for p in open {
            assert!(auth_exempt_path(p), "{p} must be auth-exempt");
        }
        let guarded = [
            // The verify-token SETTER is an owner route, not ingress.
            "/api/channels/telegram/webhook/verify-token",
            "/api/channels/messenger/webhook/extra",
            "/api/tools/run",
            "/api/chat",
            "/api/connectors/gmail/oauth/url",
            "/api/connectors/gmail/oauth/config",
            "/api/channels/messenger/oauth/start",
            "/api/connectors/gmail/oauth/callback/extra",
            // MCP OAuth: only the callback is ingress; the flow
            // starter and the client-credential paste are owner
            // routes and stay gated.
            "/api/mcp/oauth/url",
            "/api/mcp/oauth/client",
            "/api/mcp/oauth/callback/extra",
            "/api/channels",
            "/not-an-api/route",
        ];
        for p in guarded {
            assert!(!auth_exempt_path(p), "{p} must require auth");
        }
    }

    #[test]
    fn query_token_only_on_headerless_get_shapes() {
        // The two browser-primitive GETs accept ?token= …
        assert!(query_token_path("/api/browser/view", &Method::GET));
        assert!(query_token_path("/api/pages/report-1", &Method::GET));
        // … and nothing else does: mutations never, other reads never.
        assert!(!query_token_path("/api/browser/view", &Method::POST));
        assert!(!query_token_path("/api/pages/report-1", &Method::DELETE));
        assert!(!query_token_path("/api/pages", &Method::GET));
        assert!(!query_token_path("/api/bots", &Method::GET));
        assert!(!query_token_path("/api/tools/run", &Method::GET));
        assert!(!query_token_path("/api/health", &Method::GET));
    }

    #[test]
    fn constant_time_eq_behaves() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"abcd"));
        assert!(!constant_time_eq(b"", b"abc"));
    }
}
