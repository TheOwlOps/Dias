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
//!    `Authorization: Bearer <token>` or `X-Boom-Token: <token>`, where
//!    `<token>` is a random 256-bit secret generated once per install and
//!    stored at `$BOOM_HOME/.api_token` (0600, atomic write).
//! 2. **Trusted-origin bypass.** Requests whose `Origin` header proves they
//!    came from the Boom desktop shell (`tauri://…`, `https://tauri.localhost`,
//!    `http://localhost:…`, `http://127.0.0.1:…` — the Vite dev server) or
//!    that carry *no* `Origin` at all (curl, local scripts, non-browser
//!    clients) skip the token check. This is safe because a browser **always**
//!    stamps the real document origin on cross-origin requests and JavaScript
//!    cannot forge the `Origin` header (it is a forbidden header name); a
//!    hostile page at `https://evil.com` therefore always arrives with
//!    `Origin: https://evil.com` and hits the token check. Anyone able to
//!    send a request with no `Origin` is already running code on this machine
//!    as the same user — and can read the token file anyway.
//!
//!    **Exception — `POST /api/tools/run` (secret-egress GĐ0 audit E13,
//!    hardened by F1).** NEITHER bypass covers this route: a request must
//!    present a **valid token**, period. The GĐ0 rule (token OR trusted
//!    `Origin`) turned out to be forgeable by any *local* process —
//!    `Origin` is only unforgeable for *browser* JavaScript; a bot's own
//!    shell or any local binary can stamp `Origin: http://localhost:…`
//!    on a raw HTTP request, and the reviewer demonstrated exactly that
//!    reading `$BOOM_HOME/.api_token`, `providers.json` and
//!    `channels/telegram.json` raw through this route with a forged
//!    trusted Origin and no token (secret-shield review, F1 HIGH). So
//!    the desktop ToolManager now sends the token like any other
//!    authenticated client: in the Tauri app the frontend obtains it
//!    from the `api_token` Tauri command (which reads
//!    `$BOOM_HOME/.api_token` — the backend is in-process, spawned by
//!    the app itself); in the vite dev rig the developer supplies it
//!    via `VITE_BOOM_API_TOKEN` / localStorage (see
//!    `boom-desktop/src/lib/api.ts::getApiToken`). Every other route
//!    keeps the general bypass above — this exception is scoped to
//!    this one route only.
//!
//!    **Extension — admission-config writes (IDEA 2 review F1,
//!    2026-11-04).** The same carve-out now also covers every write
//!    path that can mutate IDEA 2 admission config (sender
//!    allowlists + routine accept modes): those routes configure a
//!    *security control*, so leaving them under the bypass let a bot
//!    turn's `shell_run` loosen its own admission with a plain
//!    `curl` (no Origin, or a forged trusted Origin, no token —
//!    proven live in the IDEA 2 review). The dedicated routes
//!    (`PUT …/crons/{job_id}/accept-mode`,
//!    `PUT …/binding/allowed-senders`) are token-mandatory as a
//!    whole; the two general routes that can carry admission fields
//!    (`PUT /api/bots/{id}` with a `sender_allowlist` key,
//!    `POST /api/bots/{id}/crons` with a non-null `accept_mode`) are
//!    gated only when the body actually touches those fields —
//!    non-admission writes on them keep the bypass exactly as
//!    before. The desktop attaches the token on all of these calls
//!    (same `getApiToken` hand-off as tools/run). As defense in depth the handler itself also
//!    runs broker-classified tools through the approval broker, jails
//!    fs/shell tools to a dedicated machine workspace, and redacts
//!    known secrets from results (see `routes::tools::run_tool`), so
//!    even a token-bearing request cannot read the store blind.
//! 3. **CORS allowlist** ([`is_trusted_origin`]) + **Content-Type enforcement**
//!    in [`super::JsonBody`]: `fetch(mode: "no-cors")` from a hostile page
//!    cannot set `Content-Type: application/json` (the browser downgrades it
//!    to `text/plain`), so non-JSON content types are rejected with 415.
//!
//! ### Deliberate exemptions (no token required)
//!
//! * OAuth callbacks (`/api/connectors/{id}/oauth/callback`,
//!   `/api/channels/{id}/oauth/callback`): the *user's browser* is redirected
//!   here by Google/Facebook and cannot attach a custom header.
//! * Webhook ingress (`/api/channels/{id}/webhook…`): called by external
//!   platforms (Meta, LINE, Zalo) that know nothing of our token. Payload
//!   signature verification is handled separately.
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

/// Token file name inside `$BOOM_HOME`.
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

/// Load the per-install API token from `$BOOM_HOME/.api_token`, generating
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
        eprintln!("[boom-core] {API_TOKEN_FILE} exists but is not a valid token; regenerating");
    }
    let token = generate_token()?;
    state::atomic_write_secret(dir, API_TOKEN_FILE, &token)
        .map_err(|e| format!("cannot persist {API_TOKEN_FILE}: {e}"))?;
    eprintln!(
        "[boom-core] generated new per-install API token at {}",
        path.display()
    );
    Ok(token)
}

/// [`load_or_create_api_token_in`] against the real `$BOOM_HOME`.
pub(crate) fn load_or_create_api_token() -> Result<String, String> {
    load_or_create_api_token_in(&state::boom_home_dir())
}

// ---------------------------------------------------------------------------
// Trusted origins (shared by the CORS layer and the auth bypass).
// ---------------------------------------------------------------------------

/// True when `Origin` proves the request came from the Boom desktop shell or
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
        (Some("api"), Some("providers"), Some("antigravity"), Some("callback"), None) => true,
        // …/webhook (verify GET + receive POST) and …/webhook/verify-token.
        (Some("api"), Some("channels"), Some(_), Some("webhook"), _) => true,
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

/// IDEA 2 admission-config writes that are token-mandatory as a
/// whole route (review F1): neither the no-Origin arm nor the
/// trusted-Origin arm of the bypass covers them — a valid API token
/// is required, exactly the `/api/tools/run` carve-out semantics.
/// These routes exist ONLY to mutate admission config, so there is
/// no non-admission traffic on them to preserve.
pub(crate) fn token_mandatory_path(path: &str, method: &Method) -> bool {
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    match segs.as_slice() {
        // PUT /api/bots/{id}/crons/{job_id}/accept-mode
        ["api", "bots", _, "crons", _, "accept-mode"] => *method == Method::PUT,
        // PUT /api/channels/{id}/binding/allowed-senders
        ["api", "channels", _, "binding", "allowed-senders"] => *method == Method::PUT,
        _ => false,
    }
}

/// General routes that CAN carry admission-config fields among
/// unrelated ones (review F1): the gate applies only when the body
/// actually touches admission config, so the middleware must
/// inspect these bodies (and only these) before deciding. Returns
/// `Some(true)` for the routine-create route (gate on a non-null
/// `accept_mode`), `Some(false)` for the bot-patch route (gate on
/// a `sender_allowlist` key), `None` for every other route.
pub(crate) fn admission_body_route(path: &str, method: &Method) -> Option<bool> {
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    match segs.as_slice() {
        // PUT /api/bots/{id} — the bot patch (sender_allowlist key).
        ["api", "bots", _] if *method == Method::PUT => Some(false),
        // POST /api/bots/{id}/crons — routine create (accept_mode).
        ["api", "bots", _, "crons"] if *method == Method::POST => Some(true),
        _ => None,
    }
}

/// Does this request body mutate admission config? Mirrors the
/// handlers' own field semantics exactly:
/// * bot patch: the presence of the `sender_allowlist` key (the
///   patch applies it whenever present — see `defaults.rs`).
/// * routine create: a non-null `accept_mode` (the handler filters
///   null out as "absent" — see `routes::bots::create_bot_cron`).
///
/// An unparseable / non-object body counts as TOUCHING (fail
/// closed): the middleware cannot prove it is admission-free, and
/// the handler would reject such a body anyway.
pub(crate) fn body_touches_admission_config(cron_create: bool, bytes: &[u8]) -> bool {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return true;
    };
    let Some(obj) = value.as_object() else {
        return true;
    };
    if cron_create {
        matches!(obj.get("accept_mode"), Some(v) if !v.is_null())
    } else {
        obj.contains_key("sender_allowlist")
    }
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
        .get("X-Boom-Token")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|t| !t.is_empty())
}

/// Axum middleware enforcing the per-install API token on `/api/*`.
///
/// See the module docs for the threat model. Failures answer
/// `401 {"error": "unauthorized"}`.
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
    // Preflight is answered by the CORS layer; OAuth callbacks and platform
    // webhooks cannot carry our token by construction.
    if req.method() == Method::OPTIONS || auth_exempt_path(&path) {
        return Ok(next.run(req).await);
    }
    // Trusted-origin bypass: the desktop shell / local tooling. A remote
    // hostile page always arrives with its own (untrusted) Origin, or none
    // at all when it is not a browser — the latter means code already runs
    // on this machine as this user.
    //
    // `/api/tools/run` is carved out of BOTH bypass arms (audit E13,
    // hardened by secret-shield F1): it executes arbitrary tools, and a
    // local process can forge a trusted `Origin` header at will —
    // `Origin` is only unforgeable from browser JavaScript. For this
    // route, trusted-Origin and no-Origin requests alike fall through
    // to the token check below; only a valid token passes. Every other
    // route keeps the bypass exactly as before.
    //
    // IDEA 2 review F1 extends the SAME carve-out to admission-config
    // writes (see the module doc): the dedicated allowlist /
    // accept-mode routes are token-mandatory whole, and the two
    // general routes that can carry admission fields are gated only
    // when the body touches them — which requires buffering those
    // bodies (and only those) here and rebuilding the request.
    let mut token_mandatory =
        path == "/api/tools/run" || token_mandatory_path(&path, req.method());
    let mut req = req;
    if !token_mandatory {
        if let Some(cron_create) = admission_body_route(&path, req.method()) {
            let (parts, body) = req.into_parts();
            match axum::body::to_bytes(body, super::state::MAX_BODY_BYTES + 1).await {
                Ok(bytes) => {
                    token_mandatory = body_touches_admission_config(cron_create, &bytes);
                    req = Request::from_parts(parts, axum::body::Body::from(bytes));
                }
                Err(_) => {
                    // Body unreadable / over the cap: it cannot be
                    // proven admission-free, so fail closed (the
                    // handler rejects such bodies anyway; with a
                    // token it now sees an empty one and 400s).
                    token_mandatory = true;
                    req = Request::from_parts(parts, axum::body::Body::empty());
                }
            }
        }
    }
    if !token_mandatory {
        match req.headers().get(header::ORIGIN) {
            None => return Ok(next.run(req).await),
            Some(origin) if is_trusted_origin(origin) => return Ok(next.run(req).await),
            _ => {}
        }
    }

    let authorized = bearer_token(&req)
        .map(|t| constant_time_eq(t.as_bytes(), token.as_bytes()))
        .unwrap_or(false)
        || header_token(&req)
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
            "/api/channels/telegram/webhook/verify-token",
        ];
        for p in open {
            assert!(auth_exempt_path(p), "{p} must be auth-exempt");
        }
        let guarded = [
            "/api/tools/run",
            "/api/chat",
            "/api/connectors/gmail/oauth/url",
            "/api/connectors/gmail/oauth/config",
            "/api/channels/messenger/oauth/start",
            "/api/connectors/gmail/oauth/callback/extra",
            "/api/channels",
            "/not-an-api/route",
        ];
        for p in guarded {
            assert!(!auth_exempt_path(p), "{p} must require auth");
        }
    }

    #[test]
    fn admission_config_paths_are_token_mandatory() {
        // IDEA 2 review F1: the dedicated admission-config routes.
        assert!(token_mandatory_path(
            "/api/bots/b1/crons/cron_x/accept-mode",
            &Method::PUT
        ));
        assert!(token_mandatory_path(
            "/api/channels/telegram/binding/allowed-senders",
            &Method::PUT
        ));
        // Reads / other methods on the same shapes are NOT gated.
        assert!(!token_mandatory_path(
            "/api/bots/b1/crons/cron_x/accept-mode",
            &Method::GET
        ));
        assert!(!token_mandatory_path(
            "/api/channels/telegram/binding/allowed-senders",
            &Method::POST
        ));
        // Neighbouring routes keep the general bypass.
        assert!(!token_mandatory_path("/api/bots/b1", &Method::PUT));
        assert!(!token_mandatory_path("/api/bots/b1/crons", &Method::POST));
        assert!(!token_mandatory_path(
            "/api/channels/telegram/binding",
            &Method::POST
        ));
        assert!(!token_mandatory_path("/api/tools/run", &Method::POST));
    }

    #[test]
    fn admission_body_routes_and_field_detection() {
        // IDEA 2 review F1: only the two general routes are
        // body-inspected, each for its own admission field.
        assert_eq!(
            admission_body_route("/api/bots/b1", &Method::PUT),
            Some(false)
        );
        assert_eq!(
            admission_body_route("/api/bots/b1/crons", &Method::POST),
            Some(true)
        );
        assert_eq!(admission_body_route("/api/bots/b1", &Method::POST), None);
        assert_eq!(
            admission_body_route("/api/bots/b1/crons", &Method::GET),
            None
        );
        assert_eq!(admission_body_route("/api/bots", &Method::POST), None);
        // Bot patch: the sender_allowlist key gates, nothing else.
        assert!(body_touches_admission_config(
            false,
            br#"{"sender_allowlist": []}"#
        ));
        assert!(body_touches_admission_config(
            false,
            br#"{"name": "x", "sender_allowlist": [{"channel":"telegram","sender_id":"@a"}]}"#
        ));
        assert!(!body_touches_admission_config(false, br#"{"name": "x"}"#));
        assert!(!body_touches_admission_config(false, br#"{"accept_mode": "off"}"#));
        // Routine create: a non-null accept_mode gates; null/absent
        // mirrors the handler's "absent" semantics and does not.
        assert!(body_touches_admission_config(
            true,
            br#"{"prompt": "p", "accept_mode": "observe"}"#
        ));
        assert!(!body_touches_admission_config(
            true,
            br#"{"prompt": "p", "accept_mode": null}"#
        ));
        assert!(!body_touches_admission_config(true, br#"{"prompt": "p"}"#));
        assert!(!body_touches_admission_config(
            true,
            br#"{"prompt": "p", "sender_allowlist": []}"#
        ));
        // Unparseable bodies fail closed on both routes.
        assert!(body_touches_admission_config(false, b"not json"));
        assert!(body_touches_admission_config(true, b"[1,2]"));
    }

    #[test]
    fn constant_time_eq_behaves() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"abcd"));
        assert!(!constant_time_eq(b"", b"abc"));
    }
}
