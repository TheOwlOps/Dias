//! Provider routes: `GET /api/providers`, `POST /api/providers/config`,
//! `POST /api/providers/test`, `GET /api/providers/ollama/status`.
//!
//! Responses never contain API keys (mirrors Python's contract).

use axum::{extract::State, Json};
use serde_json::{json, Value};

use super::super::{
    state::{AppState, ProviderConfig},
    ApiError, JsonBody, ProviderConfigError,
};

/// `GET /api/providers` → `{providers: [{id, name, models, needs_key,
/// default_base_url, show_base_url, allow_custom_model, has_key,
/// saved_model, saved_base_url}], active}`.
/// `saved_model`/`saved_base_url` are the stored values (not secrets) so the
/// UI can display them; the API key itself is never returned.
pub async fn list_providers(
    State(state): State<AppState>,
) -> Result<Json<Value>, ApiError> {
    let providers: Vec<Value> = state
        .providers
        .list_providers()
        .into_iter()
        .map(|m| {
            // Prefer the LIVE model list discovered from the provider
            // (plan-scoped: API key vs Plus/Max see different models)
            // when a fresh discovery is cached; the static list is the
            // fallback and is labelled via `models_source`.
            let live = crate::providers::model_discovery::cached_models(&m.id);
            let (models, models_source) = match &live {
                Some(models) => (models.clone(), "live"),
                None => (m.models.clone(), "static"),
            };
            json!({
                "id": m.id,
                "name": m.name,
                "models": models,
                "models_source": models_source,
                "needs_key": m.needs_key,
                "default_base_url": m.default_base_url,
                "show_base_url": m.show_base_url,
                "allow_custom_model": m.allow_custom_model,
                "has_key": state.providers.has_key(&m.id),
                "key_hint": state.providers.key_hint(&m.id),
                "effort": state.providers.provider_effort(&m.id),
                "saved_model": state.providers.provider_model(&m.id),
                "saved_base_url": state.providers.provider_base_url(&m.id),
            })
        })
        .collect();
    Ok(Json(json!({
        "providers": providers,
        "active": state.providers.active_provider(),
    })))
}

/// `POST /api/providers/config` — body `{provider_id, api_key?, model?, base_url?}`.
///
/// Validation mirrors `_handle_providers_config`:
/// - `provider_id` missing/blank → 400 `"provider_id is required"`
/// - non-string `api_key`/`model` → 400 `"{field} must be a string"`
/// - non-string `base_url` → 400 `"base_url must be a string"`
/// - unknown provider → 400 `"unknown provider: {id}"`
/// - empty `api_key` keeps the previously stored key (sentinel "keep
///   existing"); 400 `"{name} requires an API key"` only when no key was
///   ever stored and the provider needs one
/// - otherwise → 200 `{ok: true, provider_id}` (key never echoed back).
pub async fn save_config(
    State(state): State<AppState>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    let provider_id = match body.get("provider_id").and_then(|v| v.as_str()) {
        Some(id) if !id.trim().is_empty() => id.trim().to_string(),
        _ => return Err(ApiError::bad_request("provider_id is required")),
    };
    let api_key = match body.get("api_key") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(_) => return Err(ApiError::bad_request("api_key must be a string")),
    };
    let model = match body.get("model") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(_) => return Err(ApiError::bad_request("model must be a string")),
    };
    let base_url = match body.get("base_url") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => return Err(ApiError::bad_request("base_url must be a string")),
    };
    // Per-provider reasoning effort. Absent/null/"" keeps the stored value;
    // "default" clears it back to the provider default; anything else must
    // be low/medium/high.
    let effort = match body.get("effort") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            let t = s.trim();
            if t.is_empty() {
                None
            } else if t.eq_ignore_ascii_case("default")
                || crate::providers::EffortLevel::parse(t).is_some()
            {
                Some(t.to_ascii_lowercase())
            } else {
                return Err(ApiError::bad_request(
                    "effort must be one of: low, medium, high, default",
                ));
            }
        }
        Some(_) => return Err(ApiError::bad_request("effort must be a string")),
    };

    // The cleartext key is never logged.
    state.api_log(format!("providers/config: {provider_id}"));
    match state.providers.save_config(ProviderConfig {
        provider_id: provider_id.clone(),
        api_key,
        model,
        base_url,
        effort,
    }) {
        Ok(()) => Ok(Json(json!({ "ok": true, "provider_id": provider_id }))),
        Err(ProviderConfigError::UnknownProvider(id)) => {
            Err(ApiError::bad_request(format!("unknown provider: {id}")))
        }
        Err(ProviderConfigError::Invalid(msg)) => Err(ApiError::bad_request(msg)),
        Err(ProviderConfigError::Internal(_)) => Err(ApiError::new(
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            "failed to save provider config",
        )),
    }
}

/// `POST /api/providers/test` — body `{provider_id}` → `{ok, message}`.
/// Unknown provider → 400 `"unknown provider: {id}"`; any other failure →
/// 500 `"failed to test provider connection"`.
pub async fn test_connection(
    State(state): State<AppState>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    let provider_id = match body.get("provider_id").and_then(|v| v.as_str()) {
        Some(id) if !id.trim().is_empty() => id.trim().to_string(),
        _ => return Err(ApiError::bad_request("provider_id is required")),
    };
    match state.providers.test_connection(&provider_id).await {
        Ok((ok, message)) => Ok(Json(json!({ "ok": ok, "message": message }))),
        Err(e) => {
            // The registry reports an unknown id as `Err("unknown provider:
            // {id}")` — that's a client error, not a server failure.
            if e.starts_with("unknown provider:") {
                Err(ApiError::bad_request(e))
            } else {
                state.api_log(format!("/api/providers/test error: {e}"));
                Err(ApiError::new(
                    axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                    "failed to test provider connection",
                ))
            }
        }
    }
}

/// `GET /api/providers/ollama/status` → `{running, models}`.
/// Always 200 — the probe degrades to `{running: false, models: []}`
/// instead of failing.
pub async fn ollama_status(State(state): State<AppState>) -> Json<Value> {
    let status = state.providers.ollama_status().await;
    Json(json!({ "running": status.running, "models": status.models }))
}

// ---------------------------------------------------------------------------
// Antigravity OAuth (Google account, no API key)
// ---------------------------------------------------------------------------

use axum::extract::Query;
use std::collections::HashMap;

/// `GET /api/providers/antigravity/auth-url` → `{url}`.
///
/// The frontend opens this URL in the system browser; Google redirects back
/// to `http://localhost:18081/api/providers/antigravity/callback`.
pub async fn antigravity_auth_url(
    State(app_state): State<crate::server::state::AppState>,
) -> Json<Value> {
    // Random state to mitigate CSRF; the callback does not strictly verify
    // it (single-user desktop app), but we pass one anyway.
    let state: String = (0..16)
        .map(|_| {
            const C: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
            C[fastrand_usize(C.len())] as char
        })
        .collect();
    let url = crate::providers::antigravity::auth_url(&state, app_state.api_port);
    Json(json!({ "url": url, "state": state }))
}

fn fastrand_usize(n: usize) -> usize {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    use std::time::{SystemTime, UNIX_EPOCH};
    let mut h = DefaultHasher::new();
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
        .hash(&mut h);
    (h.finish() as usize) % n
}

/// `GET /api/providers/antigravity/callback?code=...` — Google redirects here.
/// Exchanges the code for tokens and stores them. Returns a tiny HTML page
/// telling the user they can close the tab.
pub async fn antigravity_callback(
    State(app_state): State<crate::server::state::AppState>,
    Query(params): Query<HashMap<String, String>>,
) -> Result<axum::response::Html<String>, ApiError> {
    let code = params.get("code").cloned().unwrap_or_default();
    if code.is_empty() {
        let err = params
            .get("error_description")
            .or(params.get("error"))
            .cloned()
            .unwrap_or_else(|| "missing code".to_string());
        return Ok(axum::response::Html(format!(
            "<html><body style='font-family:sans-serif'><h2>Antigravity auth failed</h2><p>{}</p></body></html>",
            html_escape(&err)
        )));
    }
    match crate::providers::antigravity::exchange_code(&code, app_state.api_port).await {
        Ok(_) => Ok(axum::response::Html(
            "<html><body style='font-family:sans-serif'><h2>Antigravity connected</h2>\
             <p>You can close this tab and return to Boom.</p></body></html>"
                .to_string(),
        )),
        Err(e) => Ok(axum::response::Html(format!(
            "<html><body style='font-family:sans-serif'><h2>Antigravity auth failed</h2><p>{}</p></body></html>",
            html_escape(&e.to_string())
        ))),
    }
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// `GET /api/providers/antigravity/status` → `{connected, email}`.
pub async fn antigravity_status() -> Json<Value> {
    match crate::providers::antigravity::AntigravityTokens::load() {
        Some(t) if t.is_connected() => Json(json!({
            "connected": true,
            "email": t.email,
        })),
        _ => Json(json!({ "connected": false })),
    }
}

/// `POST /api/providers/antigravity/disconnect` → `{ok}`.
pub async fn antigravity_disconnect() -> Json<Value> {
    crate::providers::antigravity::AntigravityTokens::clear();
    Json(json!({ "ok": true }))
}

/// `GET /api/providers/{provider}/models` — discover the LIVE model
/// list for one provider using its saved credential (plan-scoped:
/// an API key, a Plus subscription and a Max plan see different
/// models). Success → `{models, source: "live"}`; failure → the
/// static list with `source: "static"` and the discovery `error`, so
/// the UI can label what it shows honestly.
pub async fn discover_provider_models(
    axum::extract::Path(provider_id): axum::extract::Path<String>,
) -> Json<Value> {
    let known = crate::server::provider_defs::provider_defs()
        .into_iter()
        .find(|d| d.id == provider_id);
    let static_models = known
        .as_ref()
        .map(|d| d.models.clone())
        .unwrap_or_default();
    if known.is_none() {
        return Json(json!({
            "models": static_models,
            "source": "static",
            "error": format!("unknown provider: {provider_id}"),
        }));
    }
    match crate::providers::model_discovery::discover_models(&provider_id).await {
        Ok(models) => Json(json!({ "models": models, "source": "live" })),
        Err(e) => Json(json!({
            "models": static_models,
            "source": "static",
            "error": e.to_string(),
        })),
    }
}
