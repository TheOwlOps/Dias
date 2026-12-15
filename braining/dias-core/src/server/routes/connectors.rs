//! Connector HTTP endpoints (merge target:
//! `braining/dias-core/src/server/routes/connectors.rs`).
//!
//! ```text
//! GET  /api/connectors               → {connectors: [{id, name, description, auth_kind, connected}]}
//! POST /api/connectors/{id}/connect  → {connect_url, instructions}
//! POST /api/connectors/{id}/token    → {ok: true}   (body: {"code"} or {"access_token"})
//! POST /api/connectors/{id}/disconnect → {ok: true} (idempotent)
//! POST /api/connectors/email/connect → {ok: true, email, …}  (body: {email, password, …})
//! ```
//!
//! One-click OAuth (browser) flow — e.g. "Đăng nhập bằng Google":
//! ```text
//! GET  /api/connectors/{id}/oauth/config    → {ok, configured}
//! POST /api/connectors/{id}/oauth/config    → {ok: true}  (body: {client_id, client_secret})
//! GET  /api/connectors/{id}/oauth/url       → {ok, url}   (Google consent URL, redirect → callback)
//! GET  /api/connectors/{id}/oauth/callback?code=… → HTML landing page (browser tab)
//! ```
//! The UI opens the `url` in the system browser; Google redirects back to
//! the `callback` on this server, which exchanges the code and shows a
//! "you can close this tab" page. The UI polls `GET /api/connectors` to
//! detect the new `connected` state.
//!
//! Unknown ids answer 404 `{"error": "unknown connector: <id>"}` (the
//! [`crate::server::ApiError`] shape). Token values are never logged and
//! never appear in responses — the `{"code"}` / `{"access_token"}` bodies
//! are consumed and dropped inside these handlers.
//!
//! The registry is process-global: connectors are process-global
//! configuration (tokens live on disk), so sharing one registry across
//! handlers avoids threading it through [`crate::server::state::AppState`].
//! `exchange_code` may hold the mutex across an `.await` (one HTTP round
//! trip); connect flows are rare and never contend with chat turns.

use std::sync::LazyLock;

use axum::{
    extract::{Path, Query, State},
    http::{StatusCode},
    response::{Html, IntoResponse},
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::connectors::{
    load_oauth_client, oauth_client_configured, save_oauth_client, save_token, ConnectorRegistry,
    ConnectorToken,
};
use crate::server::landing_page::oauth_landing_html;
use crate::server::{
    oauth_state,
    state::AppState,
    ApiError, JsonBody,
};

static REGISTRY: LazyLock<tokio::sync::Mutex<ConnectorRegistry>> =
    LazyLock::new(|| tokio::sync::Mutex::new(ConnectorRegistry::new()));

/// `GET /api/connectors` → `{connectors: [{id, name, description, auth_kind, connected}]}`.
pub async fn list() -> Json<Value> {
    let reg = REGISTRY.lock().await;
    Json(json!({ "connectors": reg.list() }))
}

/// The steering block for an owner-picked app focus: the desktop
/// composer sends `app_hint: <connector id>` when the owner picks a
/// connected app with `@` for one turn, and the chat route appends
/// this block to that turn's system prompt (route layer, after the
/// composed prompt — the prompt-cache section order is untouched).
/// Returns None for an unknown connector id, in which case the turn
/// proceeds exactly as if no hint had been sent.
pub async fn app_hint_block(id: &str) -> Option<String> {
    let reg = REGISTRY.lock().await;
    let connector = reg.get(id)?;
    Some(app_hint_block_text(
        connector.name(),
        connector.id(),
        connector.is_connected(),
    ))
}

/// The app-focus block text (pure, unit-tested). A disconnected pick
/// still steers: the bot must say plainly that the app needs
/// connecting instead of silently substituting another tool.
pub(crate) fn app_hint_block_text(name: &str, id: &str, connected: bool) -> String {
    if connected {
        format!(
            "APP FOCUS (the owner's pick for this turn): the owner explicitly chose the connected app \"{name}\" ({id}) for this request. Prefer that app's tools for this task; if they are not loaded yet, load them with search_tools (keywords: {id}) before answering."
        )
    } else {
        format!(
            "APP FOCUS (the owner's pick for this turn): the owner chose the app \"{name}\" ({id}), but it is not connected right now. If this task needs that app, tell the owner plainly that {name} needs to be connected first (in the Connections dialog) instead of silently using something else."
        )
    }
}

/// `POST /api/connectors/{id}/connect` → `{connect_url, instructions}`.
///
/// 404 when the id is unknown; 400 with a clear, actionable message when the
/// connector cannot start a connect flow (e.g. OAuth client id not
/// configured, or an `"api_key"` connector explaining where to get a key).
#[allow(clippy::await_holding_lock)]
pub async fn connect(Path(id): Path<String>) -> Result<Json<Value>, ApiError> {
    let reg = REGISTRY.lock().await;
    let connector = reg
        .get(&id)
        .ok_or_else(|| ApiError::not_found(format!("unknown connector: {id}")))?;
    match connector.connect_url() {
        Ok(url) => Ok(Json(json!({
            "connect_url": url,
            "instructions": connector.instructions(),
        }))),
        Err(message) => Err(ApiError::bad_request(message)),
    }
}

/// `POST /api/connectors/{id}/token` → `{ok: true}`.
///
/// Holds the registry mutex across the OAuth exchange `.await`: connect flows
/// are rare and never contend with chat turns (deliberate, not a bug).
///
/// Body is either `{"code": "…"}` (OAuth2 — the connector exchanges it and
/// persists the token itself) or `{"access_token": "…"}` (API key / manual
/// token entry, stored directly; optional `"refresh_token"`, `"expires_at"`
/// (unix epoch), and `"extra"` object are accepted too).
///
/// 404 for unknown ids; 400 when neither field is present or the OAuth
/// exchange fails (provider errors are surfaced without secret material).
#[allow(clippy::await_holding_lock)]
pub async fn token(
    Path(id): Path<String>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    let code = body
        .get("code")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let access_token = body
        .get("access_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    match (code, access_token) {
        (Some(code), _) => {
            let mut reg = REGISTRY.lock().await;
            let connector = reg
                .get_mut(&id)
                .ok_or_else(|| ApiError::not_found(format!("unknown connector: {id}")))?;
            // The code is never logged. The connector persists the token
            // itself via save_token (trait contract) — it is not returned.
            connector
                .exchange_code(code)
                .await
                .map_err(ApiError::bad_request)?;
            crate::security::refresh_shield();
            Ok(Json(json!({ "ok": true })))
        }
        (None, Some(access_token)) => {
            {
                let reg = REGISTRY.lock().await;
                if reg.get(&id).is_none() {
                    return Err(ApiError::not_found(format!("unknown connector: {id}")));
                }
            }
            let tok = ConnectorToken {
                access_token: access_token.to_string(),
                refresh_token: body
                    .get("refresh_token")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
                expires_at: body.get("expires_at").and_then(Value::as_i64),
                extra: body.get("extra").cloned().unwrap_or(Value::Null),
            };
            save_token(&id, &tok)
                .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e))?;
            crate::security::refresh_shield();
            Ok(Json(json!({ "ok": true })))
        }
        (None, None) => Err(ApiError::bad_request(
            "body must contain \"code\" (OAuth2) or \"access_token\" (API key)",
        )),
    }
}

/// `POST /api/connectors/{id}/disconnect` → `{ok: true}`.
///
/// Idempotent: disconnecting a connector that was never connected still
/// returns `{ok: true}`. 404 for unknown ids.
#[allow(clippy::await_holding_lock)]
pub async fn disconnect(Path(id): Path<String>) -> Result<Json<Value>, ApiError> {
    let mut reg = REGISTRY.lock().await;
    let connector = reg
        .get_mut(&id)
        .ok_or_else(|| ApiError::not_found(format!("unknown connector: {id}")))?;
    connector
        .disconnect()
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    crate::security::refresh_shield();
    Ok(Json(json!({ "ok": true })))
}

// ---------------------------------------------------------------------------
// Password login (IMAP/SMTP email)
// ---------------------------------------------------------------------------

/// `POST /api/connectors/email/connect` — body
/// `{email, password, imap_host?, imap_port?, smtp_host?, smtp_port?}` →
/// `{ok: true, email, imap_host, imap_port, smtp_host, smtp_port}`.
///
/// The credentials are verified with a real IMAP login before anything is
/// persisted. The password is stored in the OS keychain when usable,
/// otherwise in an AES-256-GCM encrypted file — it never appears in the
/// response, is never logged, and is never written in plaintext.
/// 400 when the login fails (wrong password, unreachable host, …).
#[allow(clippy::await_holding_lock)]
pub async fn email_connect(JsonBody(body): JsonBody) -> Result<Json<Value>, ApiError> {
    let mut reg = REGISTRY.lock().await;
    let connector = reg
        .get_mut("email")
        .ok_or_else(|| ApiError::not_found("unknown connector: email"))?;
    // The password is consumed inside `connect_with_password` and dropped;
    // only the non-secret summary is returned.
    let mut summary = connector
        .connect_with_password(&Value::Object(body))
        .await
        .map_err(ApiError::bad_request)?;
    if let Value::Object(ref mut map) = summary {
        map.insert("ok".to_string(), Value::Bool(true));
    }
    crate::security::refresh_shield();
    Ok(Json(summary))
}

// ---------------------------------------------------------------------------
// One-click OAuth (browser) flow
// ---------------------------------------------------------------------------

/// Env var pairs used for OAuth client credentials, per connector id.
/// Health keeps its legacy `DIAS_HEALTH_*` pair first.
fn oauth_env_pair(id: &str) -> (&'static str, &'static str) {
    match id {
        "health" => ("DIAS_HEALTH_CLIENT_ID", "DIAS_HEALTH_CLIENT_SECRET"),
        "social" => ("DIAS_META_CLIENT_ID", "DIAS_META_CLIENT_SECRET"),
        "qbooks" => ("DIAS_INTUIT_CLIENT_ID", "DIAS_INTUIT_CLIENT_SECRET"),
        _ => ("DIAS_GOOGLE_CLIENT_ID", "DIAS_GOOGLE_CLIENT_SECRET"),
    }
}

/// Build the OAuth redirect URI from the server's own bound address
/// (`http://127.0.0.1:{api_port}/...`).
///
/// Never derived from the request's `Host` header: `Host` is
/// attacker-controlled, and a poisoned value (`Host: localhost:<attacker
/// port>`) would make the provider send the authorization code to the
/// attacker's listener. The server only ever binds 127.0.0.1, so the bound
/// address is always the right callback target.
fn redirect_uri(state: &AppState, id: &str) -> String {
    format!(
        "http://127.0.0.1:{}/api/connectors/{id}/oauth/callback",
        state.api_port
    )
}

/// `GET /api/connectors/{id}/oauth/config` → `{ok: true, configured: bool}`.
///
/// `configured` is true when OAuth client credentials are available (env or
/// UI-saved). The secret itself is never returned. 404 for unknown ids.
pub async fn oauth_config_status(Path(id): Path<String>) -> Result<Json<Value>, ApiError> {
    {
        let reg = REGISTRY.lock().await;
        if reg.get(&id).is_none() {
            return Err(ApiError::not_found(format!("unknown connector: {id}")));
        }
    }
    let (env_id, env_secret) = oauth_env_pair(&id);
    // Health also accepts the shared DIAS_GOOGLE_* pair.
    // Google connectors always have the built-in Dias default client.
    let is_google = id == "gmail" || id == "gdrive" || id == "gcalendar" || id == "health";
    let configured = is_google
        || oauth_client_configured(&id, env_id, env_secret)
        || (id == "health"
            && oauth_client_configured(&id, "DIAS_GOOGLE_CLIENT_ID", "DIAS_GOOGLE_CLIENT_SECRET"));
    Ok(Json(json!({ "ok": true, "configured": configured })))
}

/// Body for `POST /api/connectors/{id}/oauth/config`.
#[derive(Deserialize)]
pub struct OAuthConfigBody {
    #[serde(default)]
    pub client_id: String,
    #[serde(default)]
    pub client_secret: String,
}

impl std::fmt::Debug for OAuthConfigBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OAuthConfigBody")
            .field("client_id", &self.client_id)
            .field("client_secret", &"<redacted>")
            .finish()
    }
}

/// `POST /api/connectors/{id}/oauth/config` — body
/// `{client_id, client_secret}` → `{ok: true}`.
///
/// Persists the OAuth client credentials (0600) entered in the UI so the
/// one-click browser flow works without environment variables. Empty
/// values → 400. 404 for unknown ids. The secret is never echoed back.
pub async fn save_oauth_config(
    Path(id): Path<String>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    {
        let reg = REGISTRY.lock().await;
        if reg.get(&id).is_none() {
            return Err(ApiError::not_found(format!("unknown connector: {id}")));
        }
    }
    let req: OAuthConfigBody = serde_json::from_value(Value::Object(body))
        .map_err(|_| ApiError::bad_request("body must be {client_id, client_secret}"))?;
    // Validate before touching the registry: never log the values.
    let cid = req.client_id.trim();
    let csec = req.client_secret.trim();
    if cid.is_empty() || csec.is_empty() {
        return Err(ApiError::bad_request(
            "client_id and client_secret must not be empty",
        ));
    }
    save_oauth_client(&id, cid, csec)
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    // Sanity: the saved pair must actually be loadable.
    if load_oauth_client(&id).is_none() {
        return Err(ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "failed to persist OAuth client config",
        ));
    }
    crate::security::refresh_shield();
    Ok(Json(json!({ "ok": true })))
}

/// `GET /api/connectors/{id}/oauth/url` → `{ok: true, url}`.
///
/// Builds the provider consent URL with this server as the redirect target
/// (from the server's bound address, never the request Host — see
/// [`redirect_uri`]).
/// Unconfigured OAuth client → 400 with setup guidance. 404 for unknown ids.
#[allow(clippy::await_holding_lock)]
pub async fn oauth_url(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let redirect_uri = redirect_uri(&state, &id);
    let reg = REGISTRY.lock().await;
    let connector = reg
        .get(&id)
        .ok_or_else(|| ApiError::not_found(format!("unknown connector: {id}")))?;
    // Mint a single-use CSRF state bound to this connector id (after the
    // 404 check, so unknown ids never mint); the callback verifies it
    // before exchanging the code (login-CSRF protection). The state value
    // is never logged.
    let state = oauth_state::mint(&id)
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    match connector.oauth_authorize_url(&redirect_uri, &state) {
        Ok(url) => Ok(Json(json!({ "ok": true, "url": url }))),
        Err(message) => Err(ApiError::bad_request(message)),
    }
}

/// Query params for the OAuth provider redirect.
#[derive(Debug, Deserialize)]
pub struct OAuthCallbackQuery {
    #[serde(default)]
    pub code: Option<String>,
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub error_description: Option<String>,
    /// Company id some providers return in the redirect (Intuit sends
    /// `realmId` for QuickBooks; Google sends nothing extra). Passed to
    /// `exchange_code_with_callback`; ignored by connectors that do not
    /// need it.
    #[serde(default, rename = "realmId")]
    pub realm_id: Option<String>,
}

/// `GET /api/connectors/{id}/oauth/callback` — the OAuth provider redirects
/// here after the user authorizes.
///
/// Always answers with a small HTML page (this URL loads in the user's
/// browser, not in the app — see [`oauth_landing_html`], which HTML-escapes
/// every interpolated value against reflected XSS): success → 200, user
/// denied → 400, bad/missing `state` (login CSRF) → 400, bad code or
/// upstream failure → 4xx/5xx. Nothing secret is rendered. The exchanged
/// token is persisted server-side; the UI polls `GET /api/connectors` to
/// detect the new `connected` state.
#[allow(clippy::await_holding_lock)]
pub async fn oauth_callback(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<OAuthCallbackQuery>,
) -> impl IntoResponse {
    // The user denied the login on the provider's side.
    if let Some(err) = q.error.as_deref().filter(|s| !s.is_empty()) {
        let detail = q
            .error_description
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or("bạn đã từ chối cấp quyền");
        return (
            StatusCode::BAD_REQUEST,
            Html(oauth_landing_html(
                false,
                "Đăng nhập bị hủy",
                &format!("Nhà cung cấp báo lỗi: {err} — {detail}"),
            )),
        );
    }
    // Login-CSRF check: the `state` must be one this server minted for
    // this connector id, unexpired, and unused (single-use). A missing,
    // forged, expired, or replayed state means the login was not initiated
    // here → 400 and the code is never exchanged.
    let state_ok = q
        .state
        .as_deref()
        .filter(|s| !s.is_empty())
        .and_then(oauth_state::take)
        .as_deref()
        == Some(id.as_str());
    if !state_ok {
        return (
            StatusCode::BAD_REQUEST,
            Html(oauth_landing_html(
                false,
                "Đăng nhập không hợp lệ",
                "invalid oauth state — phiên đăng nhập đã hết hạn, đã được dùng, hoặc không do Dias khởi tạo; hãy bấm Connect lại trong Dias.",
            )),
        );
    }
    let Some(code) = q.code.as_deref().filter(|s| !s.trim().is_empty()) else {
        return (
            StatusCode::BAD_REQUEST,
            Html(oauth_landing_html(
                false,
                "Thiếu thông tin",
                "Nhà cung cấp không trả về mã xác thực — hãy bấm đăng nhập lại trong Dias.",
            )),
        );
    };
    let redirect_uri = redirect_uri(&state, &id);
    let mut reg = REGISTRY.lock().await;
    let connector = match reg.get_mut(&id) {
        Some(c) => c,
        None => {
            return (
                StatusCode::NOT_FOUND,
                Html(oauth_landing_html(
                    false,
                    "Không tìm thấy",
                    "Connector không tồn tại.",
                )),
            )
        }
    };
    // The code is never logged. The connector persists the token itself.
    // `realm_id` is provider callback data (Intuit's realmId for
    // QuickBooks); connectors that do not need it ignore it via the
    // default `exchange_code_with_callback`.
    match connector
        .exchange_code_with_callback(code, &redirect_uri, q.realm_id.as_deref())
        .await
    {
        Ok(()) => {
            crate::security::refresh_shield();
            (
                StatusCode::OK,
                Html(oauth_landing_html(
                    true,
                    "Kết nối thành công!",
                    "Tài khoản của bạn đã được liên kết với Dias.",
                )),
            )
        }
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            Html(oauth_landing_html(
                false,
                "Kết nối thất bại",
                &e.chars().take(300).collect::<String>(),
            )),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oauth_config_body_debug_redacts_secret() {
        let body = OAuthConfigBody {
            client_id: "cid-9".to_string(),
            client_secret: "shh-client-secret".to_string(),
        };
        let dbg = format!("{body:?}");
        assert!(!dbg.contains("shh-client-secret"), "secret leaked: {dbg}");
        assert!(dbg.contains("cid-9"), "non-secret field should print: {dbg}");
        assert!(dbg.contains("<redacted>"));
    }

    #[test]
    fn app_hint_block_connected_prefers_the_picked_app() {
        let block = app_hint_block_text("Gmail", "gmail", true);
        assert!(block.contains("Gmail"), "names the app: {block}");
        assert!(block.contains("gmail"), "carries the id: {block}");
        assert!(
            block.contains("search_tools"),
            "tells the bot how to load the tools: {block}"
        );
        assert!(
            !block.contains("not connected"),
            "a connected pick must not read as disconnected: {block}"
        );
    }

    #[test]
    fn app_hint_block_disconnected_says_so_plainly() {
        let block = app_hint_block_text("QuickBooks", "qbooks", false);
        assert!(block.contains("not connected"), "states the gap: {block}");
        assert!(
            block.contains("instead of silently using something else"),
            "forbids the silent substitution: {block}"
        );
    }

    #[tokio::test]
    async fn app_hint_block_unknown_connector_is_none() {
        assert!(app_hint_block("no-such-connector").await.is_none());
        let known = app_hint_block("gmail").await;
        assert!(known.is_some(), "a registered connector resolves");
        assert!(known.unwrap().contains("Gmail"));
    }
}
