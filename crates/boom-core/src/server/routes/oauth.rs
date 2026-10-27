//! Generic OAuth routes for subscription-based providers.
//!
//! - `GET /api/oauth/{provider}/auth-url` → `{url}` (open in browser)
//! - `GET /api/oauth/{provider}/callback?code=...` (OAuth redirect target)
//! - `GET /api/oauth/{provider}/status` → `{connected, email}`
//! - `POST /api/oauth/{provider}/disconnect` → `{ok}`
//!
//! PKCE verifiers are kept in memory keyed by the `state` param.

use axum::{
    extract::{Path, Query, State},
    Json,
};
use super::super::state::AppState;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use crate::providers::oauth::{self, OAuthConfig, Pkce};
use super::super::oauth_state;
use super::super::ApiError;

/// All OAuth-capable providers.
fn oauth_config(provider_id: &str) -> Option<&'static OAuthConfig> {
    match provider_id {
        "claude-oauth" => Some(&crate::providers::claude_oauth::CLAUDE_OAUTH_CONFIG),
        "codex-oauth" => Some(&crate::providers::codex_oauth::CODEX_OAUTH_CONFIG),
        "gemini-oauth" => Some(&crate::providers::gemini_oauth::GEMINI_OAUTH_CONFIG),
        // Antigravity has its own dedicated routes (legacy).
        _ => None,
    }
}

fn callback_url(provider_id: &str, port: u16) -> String {
    format!("http://localhost:{port}/api/oauth/{provider_id}/callback")
}

/// The redirect URI the authorize + token exchange must agree on: the
/// provider's registered fixed URI when it has one (Codex), else the
/// main server's callback on its dynamic port.
fn redirect_uri_for(provider_id: &str, cfg: &OAuthConfig, port: u16) -> String {
    match cfg.fixed_redirect_uri {
        Some(uri) => uri.to_string(),
        None => callback_url(provider_id, port),
    }
}

/// In-memory PKCE store: state → verifier.
fn pkce_store() -> &'static Mutex<HashMap<String, String>> {
    static STORE: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Consume an OAuth `state` and check it was minted for `provider_id`.
/// Single-use, 600s TTL (see `server::oauth_state`): unknown, expired,
/// replayed, or wrong-provider states all return `false`.
fn consume_valid_state(state: &str, provider_id: &str) -> bool {
    oauth_state::take(state).as_deref() == Some(provider_id)
}

/// `GET /api/oauth/{provider}/auth-url` → `{url}`.
pub async fn auth_url(
    State(app_state): State<AppState>,
    Path(provider_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let cfg = oauth_config(&provider_id)
        .ok_or_else(|| ApiError::bad_request(format!("unknown OAuth provider: {provider_id}")))?;
    // Mint a single-use CSPRNG state bound to this provider; the
    // callback consumes and strictly verifies it before exchanging the
    // code (login-CSRF protection).
    let oauth_state = oauth_state::mint(&provider_id).map_err(|e| {
        ApiError::new(axum::http::StatusCode::INTERNAL_SERVER_ERROR, e)
    })?;
    let pkce = if cfg.pkce {
        let p = Pkce::generate();
        pkce_store()
            .lock()
            .unwrap()
            .insert(oauth_state.clone(), p.verifier.clone());
        Some(p)
    } else {
        None
    };
    let url = oauth::auth_url(
        cfg,
        &redirect_uri_for(&provider_id, cfg, app_state.api_port),
        &oauth_state,
        pkce.as_ref(),
    );
    if cfg.fixed_redirect_uri.is_some() {
        ensure_fixed_callback_listener(cfg)?;
    }
    Ok(Json(json!({ "url": url, "state": oauth_state })))
}

/// `GET /api/oauth/{provider}/callback?code=...&state=...`.
pub async fn callback(
    State(app_state): State<AppState>,
    Path(provider_id): Path<String>,
    Query(params): Query<HashMap<String, String>>,
) -> Result<axum::response::Html<String>, ApiError> {
    let cfg = oauth_config(&provider_id)
        .ok_or_else(|| ApiError::bad_request(format!("unknown OAuth provider: {provider_id}")))?;
    let code = params.get("code").cloned().unwrap_or_default();
    let state = params.get("state").cloned().unwrap_or_default();
    if code.is_empty() {
        let err = params
            .get("error_description")
            .or(params.get("error"))
            .cloned()
            .unwrap_or_else(|| "missing code".to_string());
        return Ok(html_page("OAuth failed", &err));
    }
    // Login-CSRF check BEFORE any code exchange: the state must be one
    // this server minted for this provider, unexpired and unused.
    // Unknown/forged/expired/replayed/mismatched states never reach the
    // token exchange (mirrors the fixed-port listener below).
    if !consume_valid_state(&state, &provider_id) {
        app_state.api_log(format!(
            "oauth callback rejected for {provider_id}: unknown or expired state"
        ));
        return Ok(html_page(
            "OAuth failed",
            "Unknown or expired sign-in state — start the connection again from Boom.",
        ));
    }
    // Retrieve and discard the PKCE verifier.
    let pkce = pkce_store()
        .lock()
        .unwrap()
        .remove(&state)
        .map(|verifier| Pkce {
            verifier: verifier.clone(),
            challenge: String::new(), // not needed for exchange
        });
    // A PKCE flow whose verifier is missing must not degrade to a
    // verifier-less exchange — reject locally instead of relying on
    // the provider to refuse it.
    if cfg.pkce && pkce.is_none() {
        app_state.api_log(format!(
            "oauth callback rejected for {provider_id}: missing PKCE verifier"
        ));
        return Ok(html_page(
            "OAuth failed",
            "Unknown or expired sign-in state — start the connection again from Boom.",
        ));
    }
    match oauth::exchange_code(
        cfg,
        &code,
        &redirect_uri_for(&provider_id, cfg, app_state.api_port),
        pkce.as_ref(),
    ).await {
        Ok(tokens) => {
            let _ = tokens.save(&provider_id);
            Ok(html_page(
                &format!("{} connected", cfg.provider_id),
                "You can close this tab and return to Boom.",
            ))
        }
        Err(e) => Ok(html_page("OAuth failed", &e.to_string())),
    }
}

fn html_page(title: &str, body: &str) -> axum::response::Html<String> {
    let t = html_escape(title);
    let b = html_escape(body);
    axum::response::Html(format!(
        "<html><body style='font-family:sans-serif'><h2>{t}</h2><p>{b}</p></body></html>"
    ))
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// `GET /api/oauth/{provider}/status` → `{connected, email}`.
pub async fn status(Path(provider_id): Path<String>) -> Json<Value> {
    let cfg = match oauth_config(&provider_id) {
        Some(c) => c,
        None => return Json(json!({ "connected": false })),
    };
    match oauth::OAuthTokens::load(cfg.provider_id) {
        Some(t) if t.is_connected() => Json(json!({
            "connected": true,
            "email": t.email,
        })),
        _ => Json(json!({ "connected": false })),
    }
}

/// `POST /api/oauth/{provider}/disconnect` → `{ok}`.
pub async fn disconnect(Path(provider_id): Path<String>) -> Json<Value> {
    if let Some(cfg) = oauth_config(&provider_id) {
        oauth::OAuthTokens::clear(cfg.provider_id);
    }
    Json(json!({ "ok": true }))
}

// ---------------------------------------------------------------------------
// Fixed-port callback listener (Codex: http://127.0.0.1:1455/auth/callback)
// ---------------------------------------------------------------------------

/// True while the fixed-port callback listener task is alive.
fn fixed_listener_running() -> &'static Mutex<bool> {
    static RUNNING: OnceLock<Mutex<bool>> = OnceLock::new();
    RUNNING.get_or_init(|| Mutex::new(false))
}

/// Bind the provider's fixed callback address (if not already bound by
/// us) and spawn the one-flow listener. Binding happens synchronously
/// so a port conflict is reported to the user instead of silently
/// producing an authorize URL whose callback would go nowhere.
fn ensure_fixed_callback_listener(cfg: &'static OAuthConfig) -> Result<(), ApiError> {
    let uri = cfg.fixed_redirect_uri.expect("fixed uri checked by caller");
    {
        let mut running = fixed_listener_running().lock().unwrap();
        if *running {
            return Ok(());
        }
        *running = true;
    }
    // Parse host:port out of "http://127.0.0.1:1455/auth/callback".
    let authority = uri
        .split("://")
        .nth(1)
        .and_then(|rest| rest.split('/').next())
        .unwrap_or("");
    let std_listener = match std::net::TcpListener::bind(authority) {
        Ok(l) => l,
        Err(e) => {
            *fixed_listener_running().lock().unwrap() = false;
            return Err(ApiError::new(
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                format!(
                    "cannot listen for the {provider_id} sign-in callback on {authority} ({e}). \
                     Another app (often the Codex CLI itself) is using that port — close it and try again.",
                    provider_id = cfg.provider_id
                ),
            ));
        }
    };
    let _ = std_listener.set_nonblocking(true);
    tokio::spawn(run_fixed_callback_listener(cfg, std_listener));
    Ok(())
}

/// Accept connections on the fixed callback address until one complete
/// OAuth flow lands (or 15 minutes pass). A request is only acted on
/// when its `state` matches a pending PKCE entry AND the single-use
/// `oauth_state` entry minted for this provider — consuming both here
/// keeps a state single-use across this listener and the main server's
/// (auth-exempt) callback route.
async fn run_fixed_callback_listener(cfg: &'static OAuthConfig, std_listener: std::net::TcpListener) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = match tokio::net::TcpListener::from_std(std_listener) {
        Ok(l) => l,
        Err(_) => {
            *fixed_listener_running().lock().unwrap() = false;
            return;
        }
    };
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15 * 60);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        let (mut stream, _) = match tokio::time::timeout(remaining, listener.accept()).await {
            Ok(Ok(pair)) => pair,
            _ => break,
        };
        let mut buf = Vec::with_capacity(4096);
        let mut chunk = [0u8; 4096];
        let read = async {
            loop {
                if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.len() > 16384 {
                    break;
                }
                match stream.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => buf.extend_from_slice(&chunk[..n]),
                }
            }
        };
        let _ = tokio::time::timeout(std::time::Duration::from_secs(10), read).await;
        let request = String::from_utf8_lossy(&buf);
        let request_line = request.lines().next().unwrap_or("");
        let target = request_line.split_whitespace().nth(1).unwrap_or("");
        let mut parts = target.splitn(2, '?');
        let path = parts.next().unwrap_or("");
        if path != "/auth/callback" {
            let _ = stream
                .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await;
            continue;
        }
        let params = parse_query(parts.next().unwrap_or(""));
        let state = params.get("state").cloned().unwrap_or_default();
        // Consume the oauth_state entry as well as the PKCE verifier:
        // completing the flow on this surface must not leave the state
        // valid for a replay on the main callback route.
        let state_ok = oauth_state::take(&state).as_deref() == Some(cfg.provider_id);
        let verifier = pkce_store().lock().unwrap().remove(&state);
        let Some(verifier) = verifier.filter(|_| state_ok) else {
            let _ = stream
                .write_all(&http_response(&html_page(
                    "OAuth failed",
                    "Unknown or expired sign-in state — start the connection again from Boom.",
                )))
                .await;
            continue;
        };
        let pkce = Pkce {
            verifier,
            challenge: String::new(),
        };
        let code = params.get("code").cloned().unwrap_or_default();
        let page = if code.is_empty() {
            let err = params
                .get("error_description")
                .or(params.get("error"))
                .cloned()
                .unwrap_or_else(|| "missing code".to_string());
            html_page("OAuth failed", &err)
        } else {
            match oauth::exchange_code(cfg, &code, cfg.fixed_redirect_uri.unwrap(), Some(&pkce)).await {
                Ok(tokens) => {
                    let _ = tokens.save(cfg.provider_id);
                    html_page(
                        &format!("{} connected", cfg.provider_id),
                        "You can close this tab and return to Boom.",
                    )
                }
                Err(e) => html_page("OAuth failed", &e.to_string()),
            }
        };
        let _ = stream.write_all(&http_response(&page)).await;
        break;
    }
    *fixed_listener_running().lock().unwrap() = false;
}

fn http_response(html: &axum::response::Html<String>) -> Vec<u8> {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        html.0.len(),
        html.0
    )
    .into_bytes()
}

/// Parse a URL query string into decoded key/value pairs.
fn parse_query(qs: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for pair in qs.split('&') {
        if pair.is_empty() {
            continue;
        }
        let mut kv = pair.splitn(2, '=');
        let key = percent_decode(kv.next().unwrap_or(""));
        let value = percent_decode(kv.next().unwrap_or(""));
        out.insert(key, value);
    }
    out
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let hex = |b: u8| -> Option<u8> {
                    match b {
                        b'0'..=b'9' => Some(b - b'0'),
                        b'a'..=b'f' => Some(b - b'a' + 10),
                        b'A'..=b'F' => Some(b - b'A' + 10),
                        _ => None,
                    }
                };
                match (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                    (Some(hi), Some(lo)) => {
                        out.push(hi * 16 + lo);
                        i += 3;
                    }
                    _ => {
                        out.push(bytes[i]);
                        i += 1;
                    }
                }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn callback_url_uses_given_port() {
        // Regression: callback URL was hardcoded to 18081, but the server
        // runs on a dynamic api_port. It must use the real port.
        let url = callback_url("claude-oauth", 51234);
        assert_eq!(
            url,
            "http://localhost:51234/api/oauth/claude-oauth/callback"
        );
        assert!(!url.contains("18081"));
    }

    #[test]
    fn codex_redirect_uri_is_the_registered_fixed_one() {
        // OpenAI rejects any other redirect_uri for the Codex client
        // with "Invalid authorize request" (verified live 2026-10-20).
        let cfg = oauth_config("codex-oauth").unwrap();
        assert_eq!(
            redirect_uri_for("codex-oauth", cfg, 18080),
            "http://127.0.0.1:1455/auth/callback"
        );
        let claude = oauth_config("claude-oauth").unwrap();
        assert_eq!(
            redirect_uri_for("claude-oauth", claude, 18080),
            "http://localhost:18080/api/oauth/claude-oauth/callback"
        );
        // The authorize URL must carry the fixed redirect + originator.
        let url = oauth::auth_url(cfg, &redirect_uri_for("codex-oauth", cfg, 1), "st", None);
        assert!(url.contains("redirect_uri=http%3A%2F%2F127.0.0.1%3A1455%2Fauth%2Fcallback"));
        assert!(url.contains("originator=codex_cli_rs"));
    }

    #[test]
    fn consume_valid_state_accepts_state_minted_for_provider() {
        let state = oauth_state::mint("claude-oauth").expect("mint");
        assert!(consume_valid_state(&state, "claude-oauth"));
    }

    #[test]
    fn consume_valid_state_rejects_unknown_state() {
        assert!(!consume_valid_state(
            "deadbeefdeadbeefdeadbeefdeadbeef",
            "claude-oauth"
        ));
    }

    #[test]
    fn consume_valid_state_rejects_state_minted_for_other_provider() {
        let state = oauth_state::mint("gemini-oauth").expect("mint");
        assert!(!consume_valid_state(&state, "claude-oauth"));
    }

    #[test]
    fn consume_valid_state_is_single_use() {
        let state = oauth_state::mint("claude-oauth").expect("mint");
        assert!(consume_valid_state(&state, "claude-oauth"));
        assert!(
            !consume_valid_state(&state, "claude-oauth"),
            "replayed state must be rejected"
        );
    }

    #[test]
    fn parse_query_decodes_values() {
        let q = parse_query("code=4%2Fabc%3D&state=xyz&error_description=access+denied");
        assert_eq!(q.get("code").map(String::as_str), Some("4/abc="));
        assert_eq!(q.get("state").map(String::as_str), Some("xyz"));
        assert_eq!(
            q.get("error_description").map(String::as_str),
            Some("access denied")
        );
    }
}
