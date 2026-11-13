//! Provider routes: `GET /api/providers`, `POST /api/providers/config`,
//! `POST /api/providers/test`, `POST /api/providers/test-config`,
//! `GET /api/providers/ollama/status`.
//!
//! Responses never contain API keys (mirrors Python's contract).

use axum::{extract::State, Json};
use serde_json::{json, Value};

use super::super::{
    oauth_state,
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
        Ok(()) => {
            // Store mutated (save = activate): refresh the secret shield.
            crate::security::refresh_shield();
            Ok(Json(json!({ "ok": true, "provider_id": provider_id })))
        }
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
        Ok((ok, message)) => {
            if ok {
                // A successful owner-initiated test revives any parked
                // (hard-dead) combo members of this provider.
                crate::proxy::combo_client::revive_provider(&provider_id);
            }
            Ok(Json(json!({ "ok": ok, "message": message })))
        }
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

/// `POST /api/providers/test-config` — body `{provider_id, api_key?,
/// model?, base_url?}` → `{ok, message}`. Dry-run sibling of
/// `POST /api/providers/test`: probes the CANDIDATE values from the
/// request body (empty fields fall back to the stored config) and
/// NEVER persists anything — the stored config and the active
/// provider are untouched whether the probe passes or fails. Only the
/// explicit `POST /api/providers/config` (Save) stores and activates.
/// Field validation mirrors `save_config`.
pub async fn test_config(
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
    // The candidate key is never logged.
    state.api_log(format!("providers/test-config: {provider_id}"));
    match state
        .providers
        .test_candidate(ProviderConfig {
            provider_id,
            api_key,
            model,
            base_url,
            effort: None,
        })
        .await
    {
        Ok((ok, message)) => Ok(Json(json!({ "ok": ok, "message": message }))),
        Err(e) => {
            if e.starts_with("unknown provider:") {
                Err(ApiError::bad_request(e))
            } else {
                state.api_log(format!("/api/providers/test-config error: {e}"));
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
use std::sync::{Mutex, OnceLock};

/// In-memory PKCE store for the Antigravity flow: state → verifier.
fn antigravity_pkce_store() -> &'static Mutex<HashMap<String, String>> {
    static STORE: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Consume an Antigravity OAuth `state` and check it was minted by
/// `antigravity_auth_url` (bound to the literal `"antigravity"`).
/// Single-use, 600s TTL (see `server::oauth_state`): unknown, expired,
/// replayed, or foreign states all return `false`.
fn consume_valid_antigravity_state(state: &str) -> bool {
    oauth_state::take(state).as_deref() == Some("antigravity")
}

/// `GET /api/providers/antigravity/auth-url` → `{url}`.
///
/// The frontend opens this URL in the system browser; Google redirects back
/// to `http://localhost:18081/api/providers/antigravity/callback`.
pub async fn antigravity_auth_url(
    State(app_state): State<crate::server::state::AppState>,
) -> Result<Json<Value>, ApiError> {
    // The state is minted via `oauth_state` (128-bit CSPRNG, single-use,
    // 600s TTL, bound to "antigravity") and the callback strictly
    // verifies it before exchanging the code (login-CSRF protection).
    let state = oauth_state::mint("antigravity").map_err(|e| {
        ApiError::new(axum::http::StatusCode::INTERNAL_SERVER_ERROR, e)
    })?;
    // PKCE (S256): the verifier stays server-side, keyed by state, and
    // is consumed by the callback.
    let pkce = crate::providers::oauth::Pkce::generate();
    antigravity_pkce_store()
        .lock()
        .unwrap()
        .insert(state.clone(), pkce.verifier.clone());
    let url = crate::providers::antigravity::auth_url(&state, app_state.api_port, Some(&pkce));
    Ok(Json(json!({ "url": url, "state": state })))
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
        return Ok(super::oauth::callback_failure_page(&err));
    }
    // Login-CSRF check BEFORE any code exchange: the state must be one
    // this server minted for Antigravity, unexpired and unused.
    let state = params.get("state").cloned().unwrap_or_default();
    if !consume_valid_antigravity_state(&state) {
        app_state.api_log(
            "antigravity callback rejected: unknown or expired state".to_string(),
        );
        return Ok(super::oauth::callback_failure_page(
            "Unknown or expired sign-in state — start the connection again from Boom.",
        ));
    }
    // Consume the PKCE verifier stored for this state at auth-url time.
    // This flow always runs with PKCE, so a missing verifier means the
    // callback did not start through `antigravity_auth_url` — reject
    // locally instead of attempting a verifier-less exchange.
    let pkce = antigravity_pkce_store()
        .lock()
        .unwrap()
        .remove(&state)
        .map(|verifier| crate::providers::oauth::Pkce {
            verifier,
            challenge: String::new(), // not needed for exchange
        });
    let Some(pkce) = pkce else {
        app_state.api_log(
            "antigravity callback rejected: missing PKCE verifier".to_string(),
        );
        return Ok(super::oauth::callback_failure_page(
            "Unknown or expired sign-in state — start the connection again from Boom.",
        ));
    };
    match crate::providers::antigravity::exchange_code(&code, app_state.api_port, Some(&pkce))
        .await
    {
        Ok(_) => {
            crate::security::refresh_shield();
            Ok(super::oauth::callback_success_page())
        }
        Err(e) => Ok(super::oauth::callback_failure_page(&e.to_string())),
    }
}

/// `GET /api/providers/antigravity/status` → `{connected, email}`.
/// Additive: `expires_at` (unix secs) is included only when connected
/// and the stored expiry is known (> 0); omitted otherwise.
pub async fn antigravity_status() -> Json<Value> {
    match crate::providers::antigravity::AntigravityTokens::load() {
        Some(t) if t.is_connected() => {
            let mut v = json!({
                "connected": true,
                "email": t.email,
            });
            if t.expires_at > 0 {
                v["expires_at"] = json!(t.expires_at);
            }
            Json(v)
        }
        _ => Json(json!({ "connected": false })),
    }
}

/// `POST /api/providers/antigravity/disconnect` → `{ok}`.
pub async fn antigravity_disconnect() -> Json<Value> {
    crate::providers::antigravity::AntigravityTokens::clear();
    crate::security::refresh_shield();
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn antigravity_state_accepts_state_minted_for_antigravity() {
        let state = oauth_state::mint("antigravity").expect("mint");
        assert!(consume_valid_antigravity_state(&state));
    }

    #[test]
    fn antigravity_state_rejects_unknown_state() {
        assert!(!consume_valid_antigravity_state(
            "deadbeefdeadbeefdeadbeefdeadbeef"
        ));
    }

    #[test]
    fn antigravity_state_rejects_state_minted_for_other_binding() {
        let state = oauth_state::mint("claude-oauth").expect("mint");
        assert!(!consume_valid_antigravity_state(&state));
    }

    #[test]
    fn antigravity_state_is_single_use() {
        let state = oauth_state::mint("antigravity").expect("mint");
        assert!(consume_valid_antigravity_state(&state));
        assert!(
            !consume_valid_antigravity_state(&state),
            "replayed state must be rejected"
        );
    }

    // -- Status expires_at (temp BOOM_HOME, mirrors oauth_tests) ------

    struct TestHome {
        _lock: tokio::sync::MutexGuard<'static, ()>,
        _dir: tempfile::TempDir,
        old: Option<String>,
    }

    impl TestHome {
        async fn new() -> Self {
            let lock = crate::connectors::TEST_ENV_LOCK.lock().await;
            let dir = tempfile::tempdir().unwrap();
            let old = std::env::var("BOOM_HOME").ok();
            std::env::set_var("BOOM_HOME", dir.path());
            Self { _lock: lock, _dir: dir, old }
        }
    }

    impl Drop for TestHome {
        fn drop(&mut self) {
            match self.old.take() {
                Some(v) => std::env::set_var("BOOM_HOME", v),
                None => std::env::remove_var("BOOM_HOME"),
            }
        }
    }

    #[tokio::test]
    async fn antigravity_status_includes_expires_at_only_when_positive() {
        let _home = TestHome::new().await;
        crate::providers::antigravity::AntigravityTokens {
            refresh_token: "r".to_string(),
            access_token: "a".to_string(),
            expires_at: 1_893_456_000,
            email: "ag@example.com".to_string(),
            project_id: String::new(),
        }
        .save()
        .unwrap();
        let Json(v) = antigravity_status().await;
        assert_eq!(v["connected"], true);
        assert_eq!(v["email"], "ag@example.com");
        assert_eq!(v["expires_at"], 1_893_456_000);

        crate::providers::antigravity::AntigravityTokens {
            refresh_token: "r".to_string(),
            access_token: "a".to_string(),
            expires_at: 0,
            email: "ag@example.com".to_string(),
            project_id: String::new(),
        }
        .save()
        .unwrap();
        let Json(v) = antigravity_status().await;
        assert_eq!(v["connected"], true);
        assert!(v.get("expires_at").is_none(), "expires_at must be omitted when 0: {v}");
    }
}
