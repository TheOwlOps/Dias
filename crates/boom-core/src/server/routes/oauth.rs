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

/// In-memory PKCE store: state → verifier.
fn pkce_store() -> &'static Mutex<HashMap<String, String>> {
    static STORE: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn new_state() -> String {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut h = DefaultHasher::new();
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
        .hash(&mut h);
    format!("{:x}", h.finish())
}

/// `GET /api/oauth/{provider}/auth-url` → `{url}`.
pub async fn auth_url(
    State(app_state): State<AppState>,
    Path(provider_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let cfg = oauth_config(&provider_id)
        .ok_or_else(|| ApiError::bad_request(format!("unknown OAuth provider: {provider_id}")))?;
    let oauth_state = new_state();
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
        &callback_url(&provider_id, app_state.api_port),
        &oauth_state,
        pkce.as_ref(),
    );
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
    // Retrieve and discard the PKCE verifier.
    let pkce = pkce_store()
        .lock()
        .unwrap()
        .remove(&state)
        .map(|verifier| Pkce {
            verifier: verifier.clone(),
            challenge: String::new(), // not needed for exchange
        });
    match oauth::exchange_code(
        cfg,
        &code,
        &callback_url(&provider_id, app_state.api_port),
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
}
