//! Channel routes: real Telegram/Discord/Messenger connect/disconnect/test
//! plus ingress polling, and an honest inventory. Platforms this build
//! does not implement answer `unsupported` — never "not wired".

use axum::{
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{Html, IntoResponse},
    Json,
};
use base64::Engine as _;
use hmac::{Hmac, Mac};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

/// Build the Messenger OAuth redirect URI from the server's own bound
/// address (`http://127.0.0.1:{api_port}/...`).
///
/// Never derived from the request's `Host` header: `Host` is
/// attacker-controlled, and a poisoned value (`Host: localhost:<attacker
/// port>`) would make Facebook send the authorization code to the
/// attacker's listener. The server only ever binds 127.0.0.1, so the
/// bound address is always the right callback target.
fn messenger_redirect_uri(state: &AppState) -> String {
    format!(
        "http://127.0.0.1:{}/api/channels/messenger/oauth/callback",
        state.api_port
    )
}

use super::super::{
    landing_page::oauth_landing_html,
    state::{AppState, ChannelError, InboundMessage},
    check_json_content_type, parse_json_object_body, ApiError, JsonBody,
};

fn channel_error(e: ChannelError) -> ApiError {
    let status = axum::http::StatusCode::from_u16(e.status)
        .unwrap_or(axum::http::StatusCode::INTERNAL_SERVER_ERROR);
    ApiError::new(status, e.message)
}

/// `GET /api/channels` →
/// `{channels: [{id, name, status, supported, detail, bot_id,
/// auto_reply}], count}`.
///
/// `status` is one of `connected`, `not-configured`, `unsupported`
/// (Telegram additionally reports its bot username in `detail` when
/// connected). `bot_id`/`auto_reply` are the channel's stored
/// auto-reply binding (`bot_id` is `null` when unbound).
/// One channel row in the `GET /api/channels` shape (shared by
/// `list_channels` and the risk-ack route, which returns the updated
/// row). `risk_acknowledged`/`risk_acknowledged_at` are additive
/// (BBP P2): false/null for channels that never recorded an ack.
/// The channel's declared capabilities (BBP P7, design §5) as a
/// JSON value: registry v2 first, the builtin §5.2 table as the
/// fallback — the same resolution the runner consumes — or
/// `null` when neither knows the id. Additive row field:
/// existing consumers are unaffected.
fn capabilities_value(state: &AppState, id: &str) -> Value {
    use super::super::channels::model::builtin_capabilities;
    state
        .channel_adapters
        .capabilities(id)
        .or_else(|| builtin_capabilities(id))
        .map(|caps| serde_json::to_value(caps).unwrap_or(Value::Null))
        .unwrap_or(Value::Null)
}

fn channel_row(state: &AppState, id: &str) -> Value {
    let info = state.channels.info(id);
    let binding = state.channels.binding(id);
    let risk = state.channels.risk_ack(id);
    json!({
        "id": info.id,
        "name": info.name,
        "status": info.status,
        "supported": info.supported,
        "detail": info.detail,
        "bot_id": binding.bot_id,
        "auto_reply": binding.auto_reply,
        "allowed_senders": binding.sender_allowlist,
        "risk_acknowledged": risk.acknowledged,
        "risk_acknowledged_at": risk.acknowledged_at,
        "capabilities": capabilities_value(state, id),
    })
}

/// The `whatsapp-personal` row (BBP P2): a real registry channel —
/// it has a stored config, a binding and a risk-ack state — whose
/// metadata comes from its builtin manifest, not the legacy
/// registry's `info` (which does not know bridge-personal ids; the
/// existing `whatsapp` Cloud row is untouched). Status derivation:
/// a handle registered in registry v2 → `connected`; a stored
/// config (or a binding) without an in-effect acknowledgement →
/// `risk_ack_required` (the distinguishable state the desktop
/// prompts on); otherwise `not-configured`.
fn whatsapp_personal_row(state: &AppState) -> Value {
    use super::super::channels::model::ChannelManifest;
    let manifest = ChannelManifest::builtin_whatsapp_personal();
    let binding = state.channels.binding("whatsapp-personal");
    let risk = state.channels.risk_ack("whatsapp-personal");
    let registered = state
        .channel_adapters
        .adapter("whatsapp-personal")
        .is_some();
    let has_stored = binding.bot_id.is_some()
        || binding.auto_reply
        || risk.acknowledged_at.is_some()
        || super::super::channels::stored_channel_file_exists_from(
            &super::super::state::boom_home_dir(),
            "whatsapp-personal",
        );
    let (status, detail) = if registered {
        ("connected", None)
    } else if !risk.acknowledged && has_stored {
        (
            "risk_ack_required",
            Some(
                "Risk acknowledgement required before WhatsApp Personal can connect"
                    .to_string(),
            ),
        )
    } else {
        (
            "not-configured",
            Some(
                "Personal WhatsApp account — QR login via the bridge built into Boom."
                    .to_string(),
            ),
        )
    };
    json!({
        "id": manifest.id,
        "name": manifest.display_name,
        "status": status,
        "supported": true,
        "detail": detail,
        "bot_id": binding.bot_id,
        "auto_reply": binding.auto_reply,
        "risk_acknowledged": risk.acknowledged,
        "risk_acknowledged_at": risk.acknowledged_at,
        "capabilities": capabilities_value(state, "whatsapp-personal"),
        "unofficial": manifest.unofficial,
        "world": "personal",
        "default_port": manifest.transport.default_port,
    })
}

/// Shared shape of the bridge-personal rows (BBP P6, mirroring
/// `whatsapp_personal_row`): manifest-derived metadata, status from
/// real sources only — a registry-v2 handle → `connected`; else
/// `not-configured` with an honest detail (a stored config or
/// binding alone does not claim a connection). Neither Zalo nor
/// Facebook has a risk gate, so these rows NEVER emit
/// `risk_ack_required` (the `risk_acknowledged*` fields are carried
/// for shape parity with the WhatsApp row only). Capabilities ride
/// along exactly like the WhatsApp row (P7): `capabilities_value`
/// resolves registry v2 first, the builtin table as fallback, so the
/// desktop can render capability chips for these ids too.
fn bridge_personal_row(
    state: &AppState,
    manifest: &super::super::channels::model::ChannelManifest,
    not_configured_detail: &str,
) -> Value {
    let binding = state.channels.binding(&manifest.id);
    let risk = state.channels.risk_ack(&manifest.id);
    let registered = state.channel_adapters.adapter(&manifest.id).is_some();
    let has_stored = binding.bot_id.is_some()
        || binding.auto_reply
        || risk.acknowledged_at.is_some()
        || super::super::channels::stored_channel_file_exists_from(
            &super::super::state::boom_home_dir(),
            &manifest.id,
        );
    let (status, detail) = if registered {
        ("connected", None)
    } else if has_stored {
        (
            "not-configured",
            Some("Stored config exists, but the bridge is not connected yet".to_string()),
        )
    } else {
        ("not-configured", Some(not_configured_detail.to_string()))
    };
    json!({
        "id": manifest.id,
        "name": manifest.display_name,
        "status": status,
        "supported": true,
        "detail": detail,
        "bot_id": binding.bot_id,
        "auto_reply": binding.auto_reply,
        "risk_acknowledged": risk.acknowledged,
        "risk_acknowledged_at": risk.acknowledged_at,
        "capabilities": capabilities_value(state, &manifest.id),
        "unofficial": manifest.unofficial,
        "world": "personal",
        "default_port": manifest.transport.default_port,
    })
}

/// The `zalo-personal` row (BBP P6): manifest-derived like the
/// WhatsApp row; no risk gate (the Zalo supervisor never required
/// an acknowledgement).
fn zalo_personal_row(state: &AppState) -> Value {
    use super::super::channels::model::ChannelManifest;
    bridge_personal_row(
        state,
        &ChannelManifest::builtin_zalo_personal(),
        "Personal Zalo account — QR login via the bridge built into Boom.",
    )
}

/// The `facebook-personal` row (BBP P6): manifest-derived like the
/// WhatsApp row; NO risk gate — Facebook Personal never had one
/// (design §10.3), so this row never emits `risk_ack_required`.
fn facebook_personal_row(state: &AppState) -> Value {
    use super::super::channels::model::ChannelManifest;
    bridge_personal_row(
        state,
        &ChannelManifest::builtin_facebook_personal(),
        "Personal Facebook account — cookie-import login via the bridge built into Boom.",
    )
}

/// The list row for any channel id (the bridge-personal rows are
/// manifest-derived; every other id uses the legacy registry row).
fn channel_row_for(state: &AppState, id: &str) -> Value {
    match id {
        "whatsapp-personal" => whatsapp_personal_row(state),
        "zalo-personal" => zalo_personal_row(state),
        "facebook-personal" => facebook_personal_row(state),
        _ => channel_row(state, id),
    }
}

pub async fn list_channels(State(state): State<AppState>) -> Json<Value> {
    let mut channels: Vec<Value> = state
        .channels
        .channel_ids()
        .iter()
        .map(|id| channel_row(&state, id))
        .collect();
    // BBP P2 (additive): whatsapp-personal is a registry channel in
    // its own right (see `whatsapp_personal_row`); the legacy
    // `whatsapp` (Cloud) row above is untouched.
    channels.push(whatsapp_personal_row(&state));
    // BBP P6 (additive): zalo-personal + facebook-personal rows,
    // manifest-derived like WhatsApp's (deduped defensively — the
    // legacy `channel_ids()` does not contain bridge-personal ids).
    for row in [zalo_personal_row(&state), facebook_personal_row(&state)] {
        if !channels.iter().any(|c| c["id"] == row["id"]) {
            channels.push(row);
        }
    }
    Json(json!({ "channels": channels, "count": channels.len() }))
}

/// `POST /api/channels/facebook-personal/setup` — body
/// `{bot_id: string|null, auto_reply: bool}` → 200 with the
/// facebook-personal channel row plus `ok: true` (BBP P6).
///
/// Creates the FB StoredChannel the same way the risk-ack path
/// does today, through the registry's public trait surface only:
/// `set_risk_ack(id, false)` on a bridge-personal id with no config
/// creates the stored file with the placeholder token (its path-3
/// file creation), WITHOUT recording any acknowledgement —
/// Facebook has no risk gate, so setup must not manufacture one.
/// On an existing config it is a no-op merge (the two risk keys are
/// removed if present, everything else preserved). The binding is
/// then written with `set_binding` when a bot is named or
/// auto-reply is requested. The old risk-ack route keeps working
/// afterwards exactly as before.
pub async fn facebook_personal_setup(
    State(state): State<AppState>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    let bot_id = match body.get("bot_id") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            let s = s.trim();
            if s.is_empty() {
                None
            } else {
                Some(s.to_string())
            }
        }
        Some(_) => return Err(ApiError::bad_request("bot_id must be a string or null")),
    };
    let auto_reply = match body.get("auto_reply") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err(ApiError::bad_request("auto_reply must be a boolean")),
    };
    // Step 1: ensure the stored channel exists (placeholder-token
    // file creation via the existing risk-ack path, ack = false so
    // no acknowledgement is recorded).
    state
        .channels
        .set_risk_ack("facebook-personal", false)
        .map_err(channel_error)?;
    // Step 2: the binding, when the caller asked for one.
    if bot_id.is_some() || auto_reply {
        state
            .channels
            .set_binding("facebook-personal", bot_id.as_deref(), auto_reply)
            .map_err(channel_error)?;
    }
    let mut row = facebook_personal_row(&state);
    if let Some(obj) = row.as_object_mut() {
        obj.insert("ok".to_string(), Value::Bool(true));
    }
    Ok(Json(row))
}

/// `POST /api/channels/{id}/risk-ack` — body `{acknowledged: bool}`
/// → 200 with the updated channel row (the `list_channels` shape,
/// plus `ok: true`).
///
/// Records the owner's risk acknowledgement for an unofficial
/// (personal-account) channel. Meaningful for `whatsapp-personal`
/// in v1 — the supervisor registers its bridge handle and conveys
/// `account.ack_risk` only while this is acknowledged — but the
/// value is accepted and stored generically. Conventions follow
/// `set_channel_binding`: unknown channel → 404 (the same error
/// the binding route gives), a non-boolean `acknowledged` → 400,
/// absent/null → false.
pub async fn set_channel_risk_ack(
    State(state): State<AppState>,
    Path(id): Path<String>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    let acknowledged = match body.get("acknowledged") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err(ApiError::bad_request("acknowledged must be a boolean")),
    };
    match state.channels.set_risk_ack(&id, acknowledged) {
        Ok(_) => {
            let mut row = channel_row_for(&state, &id);
            if let Some(obj) = row.as_object_mut() {
                obj.insert("ok".to_string(), Value::Bool(true));
            }
            Ok(Json(row))
        }
        Err(e) => Err(channel_error(e)),
    }
}

/// `POST /api/channels/{id}/binding` — body `{bot_id?, auto_reply?}` →
/// 200 `{ok: true, id, bot_id, auto_reply}`.
///
/// Replaces the channel's auto-reply binding (the settings UI always
/// sends the full desired state): `bot_id` null/absent/empty unbinds,
/// `auto_reply` defaults to false. The write preserves the channel's
/// stored credential — binding a bot never touches the connection.
/// A `bot_id` naming a nonexistent bot → 400; `auto_reply: true`
/// without a bot → 400; unknown channel → 404; unsupported → 400;
/// unconnected channel → 400.
pub async fn set_channel_binding(
    State(state): State<AppState>,
    Path(id): Path<String>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    let bot_id = match body.get("bot_id") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            let s = s.trim();
            if s.is_empty() {
                None
            } else {
                Some(s.to_string())
            }
        }
        Some(_) => return Err(ApiError::bad_request("bot_id must be a string or null")),
    };
    let auto_reply = match body.get("auto_reply") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err(ApiError::bad_request("auto_reply must be a boolean")),
    };
    if let Some(bid) = bot_id.as_deref() {
        if state.storage.get_bot(bid).is_none() {
            return Err(ApiError::bad_request(format!("unknown bot: {bid}")));
        }
    }
    if auto_reply && bot_id.is_none() {
        return Err(ApiError::bad_request(
            "auto_reply cần một bot_id — hãy chọn bot trước khi bật tự động trả lời",
        ));
    }
    match state.channels.set_binding(&id, bot_id.as_deref(), auto_reply) {
        Ok(binding) => Ok(Json(json!({
            "ok": true,
            "id": id,
            "bot_id": binding.bot_id,
            "auto_reply": binding.auto_reply,
        }))),
        Err(e) => Err(channel_error(e)),
    }
}

/// `PUT /api/channels/{id}/binding/allowed-senders` — body
/// `{senders: [{channel, sender_id}]}` → replace the binding's
/// sender allowlist (IDEA 2 admission). Owner-facing desktop API
/// only. An empty list clears enforcement. The write touches only
/// the allowlist key — the credential and binding survive.
pub async fn set_channel_binding_allowed_senders(
    State(state): State<AppState>,
    Path(id): Path<String>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    let raw = body
        .get("senders")
        .cloned()
        .unwrap_or(Value::Array(Vec::new()));
    let senders = crate::server::admission::parse_allowed_senders(&raw)
        .map_err(ApiError::bad_request)?;
    match state.channels.set_binding_allowlist(&id, senders) {
        Ok(binding) => Ok(Json(json!({
            "ok": true,
            "id": id,
            "bot_id": binding.bot_id,
            "auto_reply": binding.auto_reply,
            "allowed_senders": binding.sender_allowlist,
        }))),
        Err(e) => Err(channel_error(e)),
    }
}

/// `POST /api/channels/{id}/connect` — body `{token}` →
/// 200 `{ok: true, id, bot_username, message}`. (BBP P4: for
/// `slack` the body may also carry an optional `app_token`,
/// persisted into the stored channel's secrets after connect.)
///
/// The token is verified live against the platform API *before* it is
/// persisted; a rejected token is never saved. Missing token → 400,
/// unknown channel → 404, unsupported channel → 400, rejected token →
/// 502. The token never appears in the response.
pub async fn connect_channel(
    State(state): State<AppState>,
    Path(id): Path<String>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    let token = match body.get("token").and_then(|v| v.as_str()) {
        Some(t) if !t.trim().is_empty() => t.trim().to_string(),
        _ => return Err(ApiError::bad_request("token is required")),
    };
    // BBP P4 (additive, Slack only): an OPTIONAL `app_token`
    // (the app-level `xapp-...` token Socket Mode needs beside
    // the bot token) may ride along in the connect body. Other
    // channels ignore the field exactly as they ignore any
    // unknown field today. Absent/blank for Slack = the stored
    // app token (if any) is preserved untouched.
    let app_token = if id == "slack" {
        body.get("app_token")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    } else {
        None
    };
    // Drop the cleartext as soon as the registry call returns; the
    // registry itself never echoes it back.
    let result = state.channels.connect(&id, &token).await;
    drop(token);
    match result {
        Ok(info) => {
            crate::security::refresh_shield();
            // Persist the app token AFTER the successful connect
            // (connect verified + wrote the credential file
            // first, preserving any previously stored secrets);
            // merging it in second means a failed secret write is
            // reported rather than leaving a half-saved connect.
            if let Some(secret) = app_token {
                let stored = state
                    .channels
                    .set_channel_secret(&id, "app_token", &secret);
                drop(secret);
                if let Err(e) = stored {
                    return Err(channel_error(e));
                }
            }
            Ok(Json(json!({
                "ok": true,
                "id": id,
                "bot_username": info.bot_username,
                "message": info.message,
            })))
        }
        Err(e) => Err(channel_error(e)),
    }
}

/// `POST /api/channels/{id}/disconnect` → 200 `{ok: true, id}`.
/// Idempotent: disconnecting an unconfigured channel still succeeds.
/// Unknown channel → 404, unsupported → 400.
pub async fn disconnect_channel(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    match state.channels.disconnect(&id) {
        Ok(()) => {
            crate::security::refresh_shield();
            Ok(Json(json!({ "ok": true, "id": id })))
        }
        Err(e) => Err(channel_error(e)),
    }
}

/// `POST /api/channels/{id}/test` — body `{chat_id?, message?}` →
/// 200 `{ok: true, id, message}`.
///
/// With `chat_id` the channel sends a real test message through the
/// platform API; without it the stored credential is re-verified.
/// Unconnected channel → 400, rejected credential → 502.
pub async fn test_channel(
    State(state): State<AppState>,
    Path(id): Path<String>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    let chat_id = body
        .get("chat_id")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.trim().to_string());
    let message = body
        .get("message")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());
    match state
        .channels
        .test(&id, chat_id.as_deref(), message.as_deref())
        .await
    {
        Ok(msg) => Ok(Json(json!({ "ok": true, "id": id, "message": msg }))),
        Err(e) => Err(channel_error(e)),
    }
}

/// Query params for `GET /api/channels/{id}/updates`.
#[derive(Debug, Deserialize)]
pub struct UpdatesQuery {    /// Optional chat filter: Telegram chat id, Discord channel id,
    /// Messenger PSID.
    pub chat_id: Option<String>,
    /// Cursor: last seen update/message id (exclusive).
    pub after: Option<String>,
}

/// `GET /api/channels/{id}/updates?chat_id&after` → 200
/// `{ok: true, id, messages: [{id, chat_id, sender, text, ts}], count}`.
///
/// Polls the platform for inbound messages (ingress):
/// - Telegram: `getUpdates` (short poll, `after` = last `update_id`).
/// - Discord: recent channel messages (`chat_id` = channel id required,
///   `after` = last message id).
/// - Messenger: 501 — no polling API exists; ingress needs a webhook
///   (see `docs/channels.md`).
///
/// Unconnected channel → 400, unknown → 404, unsupported → 400.
pub async fn poll_updates(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<UpdatesQuery>,
) -> Result<Json<Value>, ApiError> {
    match state
        .channels
        .poll_updates(&id, q.chat_id.as_deref(), q.after.as_deref())
        .await
    {
        Ok(messages) => Ok(Json(json!({
            "ok": true,
            "id": id,
            "messages": messages,
            "count": messages.len(),
        }))),
        Err(e) => Err(channel_error(e)),
    }
}

// ---------------------------------------------------------------------------
// Messenger Facebook OAuth login flow
//
// The user clicks "Connect with Facebook" in the UI: the backend mints a
// login URL, the system browser opens Facebook, and Facebook redirects
// back to this server's own callback URL (localhost). The callback
// exchanges the code, picks the first managed Page, and persists its Page
// token — the user never pastes a token by hand.
// ---------------------------------------------------------------------------

/// `GET /api/channels/messenger/oauth/config` →
/// `{ok: true, configured: bool, app_id: string|null}`.
///
/// `app_id` is a public identifier (not a secret); the app secret is
/// never returned.
pub async fn messenger_oauth_config_status(State(state): State<AppState>) -> Json<Value> {
    match state.channels.messenger_oauth_config() {
        Some(cfg) => Json(json!({ "ok": true, "configured": true, "app_id": cfg.app_id })),
        None => Json(json!({ "ok": true, "configured": false, "app_id": Value::Null })),
    }
}

/// Body for `POST /api/channels/messenger/oauth/config`.
#[derive(Deserialize)]
pub struct MessengerOAuthConfigBody {
    #[serde(default)]
    pub app_id: String,
    #[serde(default)]
    pub app_secret: String,
}

impl std::fmt::Debug for MessengerOAuthConfigBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MessengerOAuthConfigBody")
            .field("app_id", &self.app_id)
            .field("app_secret", &"<redacted>")
            .finish()
    }
}

/// `POST /api/channels/messenger/oauth/config` — body
/// `{app_id, app_secret}` → `{ok: true}`.
///
/// Stores the Facebook App credentials (0600). Get them at
/// https://developers.facebook.com → create an app → add the
/// "Facebook Login" product. Empty values → 400.
pub async fn save_messenger_oauth_config(
    State(state): State<AppState>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    let req: MessengerOAuthConfigBody = serde_json::from_value(Value::Object(body))
        .map_err(|_| ApiError::bad_request("body must be {app_id, app_secret}"))?;
    match state
        .channels
        .save_messenger_oauth_config(req.app_id.trim(), req.app_secret.trim())
    {
        Ok(()) => {
            crate::security::refresh_shield();
            Ok(Json(json!({ "ok": true })))
        }
        Err(e) => Err(channel_error(e)),
    }
}

/// `GET /api/channels/messenger/oauth/start` →
/// `{ok: true, url}`.
///
/// Builds the Facebook Login URL with this server as the redirect target
/// (from the server's bound address, never the request Host — see
/// [`messenger_redirect_uri`]).
/// Unconfigured app → 400 with setup guidance.
pub async fn messenger_oauth_start(
    State(state): State<AppState>,
) -> Result<Json<Value>, ApiError> {
    let redirect_uri = messenger_redirect_uri(&state);
    match state.channels.messenger_oauth_start(&redirect_uri) {
        Ok(url) => Ok(Json(json!({ "ok": true, "url": url }))),
        Err(e) => Err(channel_error(e)),
    }
}

/// Query params for the Facebook redirect.
#[derive(Debug, Deserialize)]
pub struct MessengerOAuthCallbackQuery {
    #[serde(default)]
    pub code: Option<String>,
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub error_description: Option<String>,
}

/// `GET /api/channels/messenger/oauth/callback` — Facebook redirects here.
///
/// Always answers with a small HTML page (this URL loads in the user's
/// browser, not in the app): success → 200, user denied → 400, bad
/// state/code or upstream failure → 4xx/5xx. Nothing secret is rendered;
/// every interpolated value is HTML-escaped (reflected-XSS safe).
pub async fn messenger_oauth_callback(
    State(state): State<AppState>,
    Query(q): Query<MessengerOAuthCallbackQuery>,
) -> impl IntoResponse {
    // The user denied the login on Facebook's side.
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
                &format!("Facebook báo lỗi: {err} — {detail}"),
            )),
        );
    }
    let (Some(code), Some(cb_state)) = (q.code.as_deref(), q.state.as_deref()) else {
        return (
            StatusCode::BAD_REQUEST,
            Html(oauth_landing_html(
                false,
                "Thiếu thông tin",
                "Facebook không trả về mã xác thực — hãy bấm Connect lại trong Boom.",
            )),
        );
    };
    let redirect_uri = messenger_redirect_uri(&state);
    match state
        .channels
        .messenger_oauth_callback(code, cb_state, &redirect_uri)
        .await
    {
        Ok(page_name) => {
            crate::security::refresh_shield();
            (
                StatusCode::OK,
                Html(oauth_landing_html(
                    true,
                    "Đã kết nối Messenger",
                    &format!("Page “{page_name}” đã được liên kết với Boom."),
                )),
            )
        }
        Err(e) => {
            let status =
                StatusCode::from_u16(e.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            (
                status,
                Html(oauth_landing_html(false, "Kết nối thất bại", &e.message)),
            )
        }
    }
}

// ---------------------------------------------------------------------------
// Webhook ingress: Messenger / WhatsApp / LINE / Zalo
//
// Platforms without a polling API deliver inbound messages to a webhook
// URL the user registers on their developer console. Boom exposes one
// endpoint per platform; verified events are parsed into InboundMessage
// and pushed to the registry's webhook queue, which
// `GET /api/channels/{id}/updates` drains.
// ---------------------------------------------------------------------------

/// Query params for Meta webhook verification (`hub.mode`,
/// `hub.verify_token`, `hub.challenge`).
#[derive(Debug, Deserialize)]
pub struct WebhookVerifyQuery {
    #[serde(default, rename = "hub.mode")]
    pub hub_mode: Option<String>,
    #[serde(default, rename = "hub.verify_token")]
    pub hub_verify_token: Option<String>,
    #[serde(default, rename = "hub.challenge")]
    pub hub_challenge: Option<String>,
}

/// Shared Meta (Messenger/WhatsApp) webhook verification: Facebook sends
/// `GET ?hub.mode=subscribe&hub.verify_token=...&hub.challenge=...`.
/// We echo the challenge only when the verify token matches the one the
/// user configured (via `POST /api/channels/{id}/webhook/verify-token`).
fn verify_meta_webhook(
    registry: &dyn super::super::state::ChannelRegistry,
    id: &str,
    q: &WebhookVerifyQuery,
) -> Result<String, ApiError> {
    let mode_ok = q.hub_mode.as_deref() == Some("subscribe");
    let challenge = q.hub_challenge.as_deref().filter(|s| !s.is_empty());
    let provided = q.hub_verify_token.as_deref().unwrap_or("");
    let expected = registry.webhook_verify_token(id);
    match (mode_ok, challenge, expected) {
        // The verify token is a shared secret: compare in constant
        // time, like every other secret comparison in the server
        // (auth::constant_time_eq), not with `==`.
        (true, Some(c), Some(exp))
            if crate::server::auth::constant_time_eq(provided.as_bytes(), exp.as_bytes()) =>
        {
            Ok(c.to_string())
        }
        (true, Some(_), Some(_)) => Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "webhook verify_token mismatch",
        )),
        (true, Some(_), None) => Err(ApiError::bad_request(
            "webhook verify token chưa được cấu hình — POST /api/channels/{id}/webhook/verify-token trước",
        )),
        _ => Err(ApiError::bad_request("invalid webhook verification request")),
    }
}

/// `GET /api/channels/messenger/webhook` — Meta verification handshake.
pub async fn messenger_webhook_verify(
    State(state): State<AppState>,
    Query(q): Query<WebhookVerifyQuery>,
) -> Result<String, ApiError> {
    verify_meta_webhook(state.channels.as_ref(), "messenger", &q)
}

// ---------------------------------------------------------------------------
// Inbound webhook signature verification
// ---------------------------------------------------------------------------

/// Which platform signature scheme guards an inbound webhook route.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WebhookScheme {
    /// Meta (Messenger/WhatsApp):
    /// `X-Hub-Signature-256: sha256=<hex HMAC-SHA256(raw body, app secret)>`.
    Meta,
    /// LINE:
    /// `X-Line-Signature: <base64 HMAC-SHA256(raw body, channel secret)>`.
    Line,
    /// Zalo OA:
    /// `X-ZEvent-Signature: mac=<hex SHA256(app_id + raw body + timestamp +
    /// app secret)>` (per Zalo's OA webhook documentation; `app_id` and
    /// `timestamp` are read from the JSON body).
    Zalo,
}

/// Decode hex (either case); `None` on odd length or bad digits.
fn hex_decode(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(s.len() / 2);
    for i in (0..s.len()).step_by(2) {
        out.push(u8::from_str_radix(&s[i..i + 2], 16).ok()?);
    }
    Some(out)
}

/// Constant-time equality for digests (lengths are not secret here).
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// HMAC-SHA256 of `body` under `key`, compared in constant time
/// (`hmac::Mac::verify_slice`) against `expected`.
fn hmac_sha256_verify(key: &[u8], body: &[u8], expected: &[u8]) -> bool {
    match Hmac::<Sha256>::new_from_slice(key) {
        Ok(mut mac) => {
            mac.update(body);
            mac.verify_slice(expected).is_ok()
        }
        // Unreachable: HMAC accepts any key length.
        Err(_) => false,
    }
}

/// Verify the raw webhook body against the platform's signature header.
///
/// Runs on the *raw* bytes, before JSON parsing — a parsed-then-reserialized
/// body would not match the platform's signature. Returns `Ok(())` when the
/// signature is present and valid; `Err(reason)` otherwise, in which case the
/// caller must answer 401 and never trust the payload.
fn verify_webhook_signature(
    scheme: WebhookScheme,
    headers: &HeaderMap,
    raw_body: &[u8],
    secret: &str,
    body_json: &Value,
) -> Result<(), String> {
    let header_value = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .trim()
            .to_string()
    };
    match scheme {
        WebhookScheme::Meta => {
            let sig = header_value("x-hub-signature-256");
            let hex = sig
                .strip_prefix("sha256=")
                .filter(|h| !h.is_empty())
                .ok_or("missing or malformed X-Hub-Signature-256 header")?;
            let expected =
                hex_decode(hex).ok_or("X-Hub-Signature-256 is not valid hex")?;
            if hmac_sha256_verify(secret.as_bytes(), raw_body, &expected) {
                Ok(())
            } else {
                Err("invalid X-Hub-Signature-256".to_string())
            }
        }
        WebhookScheme::Line => {
            let sig = header_value("x-line-signature");
            if sig.is_empty() {
                return Err("missing X-Line-Signature header".to_string());
            }
            let expected = base64::engine::general_purpose::STANDARD
                .decode(sig.as_bytes())
                .map_err(|_| "X-Line-Signature is not valid base64".to_string())?;
            if hmac_sha256_verify(secret.as_bytes(), raw_body, &expected) {
                Ok(())
            } else {
                Err("invalid X-Line-Signature".to_string())
            }
        }
        WebhookScheme::Zalo => {
            let sig = header_value("x-zevent-signature");
            let hex = sig
                .strip_prefix("mac=")
                .filter(|h| !h.is_empty())
                .ok_or("missing or malformed X-ZEvent-Signature header")?;
            let expected =
                hex_decode(hex).ok_or("X-ZEvent-Signature is not valid hex")?;
            // Zalo signs app_id + raw JSON + timestamp + secret with plain
            // SHA256 (not HMAC) — per Zalo's OA webhook documentation.
            let app_id = body_json
                .get("app_id")
                .and_then(Value::as_str)
                .unwrap_or("");
            let timestamp = body_json
                .get("timestamp")
                .and_then(Value::as_str)
                .unwrap_or("");
            let mut hasher = Sha256::new();
            hasher.update(app_id.as_bytes());
            hasher.update(raw_body);
            hasher.update(timestamp.as_bytes());
            hasher.update(secret.as_bytes());
            let digest = hasher.finalize();
            if ct_eq(&digest, &expected) {
                Ok(())
            } else {
                Err("invalid X-ZEvent-Signature".to_string())
            }
        }
    }
}

/// Shared ingress guard for the four webhook POST routes.
///
/// 1. When the channel has a stored app secret, the platform's signature
///    header MUST verify against the raw body — otherwise 401 and the body
///    is never trusted. (A forged webhook is a prompt-injection vector:
///    fake sender → fake instructions fed to the agent.)
/// 2. When no secret is stored, log a warning and accept the payload —
///    backward compatible with setups that never configured one; rejecting
///    outright would break existing working webhooks. The warning tells the
///    operator exactly how to close the gap.
/// 3. The `JsonBody` Content-Type gate and JSON-object parsing apply
///    unchanged (identical contract to every other JSON route).
fn verified_webhook_body(
    channel_id: &str,
    scheme: WebhookScheme,
    registry: &dyn super::super::state::ChannelRegistry,
    headers: &HeaderMap,
    raw_body: &[u8],
) -> Result<Map<String, Value>, ApiError> {
    // Content-Type gate first (cheap; same contract as JsonBody).
    check_json_content_type(headers, raw_body)?;
    // Parse before verifying: Zalo's scheme needs fields out of the JSON,
    // and parsing alone trusts nothing — messages are only queued when the
    // signature check below (or the explicit no-secret path) allows it.
    let map = parse_json_object_body(raw_body)?;
    match registry.webhook_app_secret(channel_id) {
        Some(secret) => {
            let json = Value::Object(map.clone());
            verify_webhook_signature(scheme, headers, raw_body, &secret, &json).map_err(
                |reason| {
                    // Never log the secret or the received signature.
                    ApiError::new(
                        StatusCode::UNAUTHORIZED,
                        format!("webhook signature rejected: {reason}"),
                    )
                },
            )?;
        }
        None => {
            eprintln!(
                "[boom-core] WARNING: webhook for '{channel_id}' accepted WITHOUT signature \
                 verification — no app secret stored. Configure the channel's app secret to \
                 enable HMAC verification (X-Hub-Signature-256 / X-Line-Signature / \
                 X-ZEvent-Signature); until then anyone who can reach this port can forge events."
            );
        }
    }
    Ok(map)
}

/// IDEA 1 webhook durability: intake one durable channel ticket
/// per verified inbound message, alongside the in-memory webhook
/// queue push. The queue alone is memory-only — a restart between
/// the platform's 200 and the runner's drain would lose acked
/// work; the ticket (full message payload) survives, and the
/// ticket pump re-drives it. Only bound channels are intaked (an
/// unbound channel has no auto-reply work to make durable). The
/// later runner intake of the same message finds this ticket in
/// `pending` and claims it — accept-once, no double dispatch.
fn intake_webhook_tickets(state: &AppState, channel: &str, msgs: &[InboundMessage]) {
    if let Some(binding) = state.channels.auto_reply_binding(channel) {
        for m in msgs {
            state
                .tickets
                .intake(crate::server::tickets::NewTicket::channel(
                    &binding.bot_id,
                    channel,
                    m,
                ));
        }
    }
}

/// `POST /api/channels/messenger/webhook` — receive Messenger events.
///
/// The raw body is HMAC-verified (`X-Hub-Signature-256`) against the stored
/// Meta app secret before anything is parsed or queued.
pub async fn messenger_webhook_receive(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>, ApiError> {
    // Only accept events for a connected channel.
    if state.channels.info("messenger").status != "connected" {
        return Err(ApiError::bad_request("messenger chưa được kết nối"));
    }
    let body = verified_webhook_body(
        "messenger",
        WebhookScheme::Meta,
        state.channels.as_ref(),
        &headers,
        &body,
    )?;
    let msgs = super::super::channels::messenger::parse_webhook(&Value::Object(body));
    let count = msgs.len();
    intake_webhook_tickets(&state, "messenger", &msgs);
    state.channels.push_webhook_messages("messenger", msgs);
    Ok(Json(json!({ "ok": true, "received": count })))
}

/// `GET /api/channels/whatsapp/webhook` — Meta verification handshake
/// (same scheme as Messenger).
pub async fn whatsapp_webhook_verify(
    State(state): State<AppState>,
    Query(q): Query<WebhookVerifyQuery>,
) -> Result<String, ApiError> {
    verify_meta_webhook(state.channels.as_ref(), "whatsapp", &q)
}

/// `POST /api/channels/whatsapp/webhook` — receive WhatsApp events.
///
/// Same Meta signature scheme as Messenger (`X-Hub-Signature-256`, same app
/// secret): the raw body is HMAC-verified before parsing.
pub async fn whatsapp_webhook_receive(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>, ApiError> {
    if state.channels.info("whatsapp").status != "connected" {
        return Err(ApiError::bad_request("whatsapp chưa được kết nối"));
    }
    let body = verified_webhook_body(
        "whatsapp",
        WebhookScheme::Meta,
        state.channels.as_ref(),
        &headers,
        &body,
    )?;
    let msgs = super::super::channels::whatsapp::parse_webhook(&Value::Object(body));
    let count = msgs.len();
    intake_webhook_tickets(&state, "whatsapp", &msgs);
    state.channels.push_webhook_messages("whatsapp", msgs);
    Ok(Json(json!({ "ok": true, "received": count })))
}

/// `POST /api/channels/line/webhook` — receive LINE events.
///
/// The raw body is HMAC-verified (`X-Line-Signature`) against the stored
/// LINE channel secret before parsing. When no channel secret is stored
/// the request is accepted with a warning (backward compatible).
pub async fn line_webhook_receive(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>, ApiError> {
    if state.channels.info("line").status != "connected" {
        return Err(ApiError::bad_request("line chưa được kết nối"));
    }
    let body = verified_webhook_body(
        "line",
        WebhookScheme::Line,
        state.channels.as_ref(),
        &headers,
        &body,
    )?;
    let msgs = super::super::channels::line::parse_webhook(&Value::Object(body));
    let count = msgs.len();
    intake_webhook_tickets(&state, "line", &msgs);
    state.channels.push_webhook_messages("line", msgs);
    // LINE expects a fast 200; the body is ignored.
    Ok(Json(json!({ "ok": true, "received": count })))
}

/// `POST /api/channels/zalo/webhook` — receive Zalo OA events.
///
/// The raw body is verified (`X-ZEvent-Signature`) against the stored Zalo
/// app secret before parsing. When no app secret is stored the request is
/// accepted with a warning (backward compatible).
pub async fn zalo_webhook_receive(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>, ApiError> {
    if state.channels.info("zalo").status != "connected" {
        return Err(ApiError::bad_request("zalo chưa được kết nối"));
    }
    let body = verified_webhook_body(
        "zalo",
        WebhookScheme::Zalo,
        state.channels.as_ref(),
        &headers,
        &body,
    )?;
    let msgs = super::super::channels::zalo::parse_webhook(&Value::Object(body));
    let count = msgs.len();
    intake_webhook_tickets(&state, "zalo", &msgs);
    state.channels.push_webhook_messages("zalo", msgs);
    Ok(Json(json!({ "ok": true, "received": count })))
}

/// Bounded in-memory seen-set of Feishu `message_id`s already
/// queued by the webhook route: Feishu redelivers events on any
/// non-200 or timeout, and a redelivery must not queue a second
/// copy. Bounded at 1000 ids (oldest evicted) — the runner's
/// persisted seen-set is the cross-restart dedupe; this one only
/// covers redelivery within one process lifetime.
fn feishu_message_already_seen(message_id: &str) -> bool {
    use std::collections::{HashSet, VecDeque};
    use std::sync::{Mutex, OnceLock};
    static SEEN: OnceLock<Mutex<(HashSet<String>, VecDeque<String>)>> = OnceLock::new();
    let seen = SEEN.get_or_init(|| Mutex::new((HashSet::new(), VecDeque::new())));
    let Ok(mut guard) = seen.lock() else {
        return false;
    };
    let (set, order) = &mut *guard;
    if !set.insert(message_id.to_string()) {
        return true;
    }
    order.push_back(message_id.to_string());
    const MAX_SEEN: usize = 1000;
    while order.len() > MAX_SEEN {
        if let Some(old) = order.pop_front() {
            set.remove(&old);
        }
    }
    false
}

/// `POST /api/channels/feishu/webhook` — receive Feishu events.
///
/// FAIL-CLOSED (Amendment A §3): this endpoint is NEW, so unlike the
/// legacy fail-open webhook routes above it rejects everything it
/// cannot verify, and queues nothing on any failure:
/// 1. When the payload is encrypted (`{encrypt: ...}`), a stored
///    Encrypt Key is required, the `x-lark-signature` header must
///    verify over the raw body, and decryption must succeed — any
///    failure is a 400/401 with nothing queued. Conversely, when a
///    non-empty Encrypt Key IS stored, a payload WITHOUT an
///    `encrypt` field is a downgrade and is rejected: once the user
///    has opted into encryption, plaintext is not legitimate traffic.
/// 2. The payload's verification token (top-level `token` for
///    URL-verification / schema 1.0, `header.token` for schema 2.0)
///    must equal the stored Verification Token — a missing stored
///    token or a mismatch is rejected, nothing queued.
/// 3. URL-verification challenges are answered only after the token
///    check. Events additionally require the channel to be connected
///    (mirroring the sibling routes), are deduplicated by
///    `message_id`, parsed, and queued for
///    `GET /api/channels/feishu/updates`.
pub async fn feishu_webhook_receive(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>, ApiError> {
    use super::super::channels::feishu;
    let raw = String::from_utf8(body.to_vec())
        .map_err(|_| ApiError::bad_request("feishu webhook body must be UTF-8"))?;
    let mut payload: Value = serde_json::from_str(&raw)
        .map_err(|_| ApiError::bad_request("feishu webhook body must be a JSON object"))?;
    if !payload.is_object() {
        return Err(ApiError::bad_request(
            "feishu webhook body must be a JSON object",
        ));
    }
    // 1. Encrypted payload: signature + decryption, fail-closed.
    if let Some(encrypt) = payload
        .get("encrypt")
        .and_then(Value::as_str)
        .map(|s| s.to_string())
    {
        let encrypt_key = state
            .channels
            .channel_secret("feishu", "encrypt_key")
            .ok_or_else(|| {
                ApiError::bad_request(
                    "feishu encrypted webhook received but no encrypt key is stored",
                )
            })?;
        let header = |name: &str| {
            headers
                .get(name)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string()
        };
        if !feishu::verify_signature(
            &encrypt_key,
            &header("x-lark-request-timestamp"),
            &header("x-lark-request-nonce"),
            &raw,
            &header("x-lark-signature"),
        ) {
            return Err(ApiError::new(
                StatusCode::UNAUTHORIZED,
                "feishu webhook signature rejected",
            ));
        }
        payload = feishu::decrypt_payload(&encrypt_key, &encrypt)
            .map_err(ApiError::bad_request)?;
    } else if state
        .channels
        .channel_secret("feishu", "encrypt_key")
        .is_some_and(|k| !k.trim().is_empty())
    {
        // 1b. Encrypt-key downgrade guard: an Encrypt Key is stored,
        // so the user opted into encrypted delivery — a plaintext
        // payload (no usable `encrypt` field) must not be accepted
        // on the strength of the verification token alone.
        return Err(ApiError::bad_request(
            "feishu webhook must be encrypted — an encrypt key is configured but the payload has no encrypt field",
        ));
    }
    // 2. Verification-token check, fail-closed.
    let expected = state
        .channels
        .channel_secret("feishu", "verification_token")
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::UNAUTHORIZED,
                "feishu verification token chưa được cấu hình — webhook đóng (fail-closed)",
            )
        })?;
    // Constant-time compare: the verification token is a shared
    // secret (same rule as the Meta verify token above).
    let token_ok = feishu::webhook_token(&payload)
        .map(|t| crate::server::auth::constant_time_eq(t.as_bytes(), expected.as_bytes()))
        .unwrap_or(false);
    if !token_ok {
        return Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "feishu webhook verification token mismatch",
        ));
    }
    // 3. URL verification handshake.
    if let Some(challenge) = feishu::url_verification_challenge(&payload) {
        return Ok(Json(json!({ "challenge": challenge })));
    }
    // 4. Events: connected channel only, dedupe, parse, queue.
    if state.channels.info("feishu").status != "connected" {
        return Err(ApiError::bad_request("feishu chưa được kết nối"));
    }
    let mut msgs = feishu::parse_webhook(&payload);
    msgs.retain(|m| m.id.is_empty() || !feishu_message_already_seen(&m.id));
    intake_webhook_tickets(&state, "feishu", &msgs);
    state.channels.push_webhook_messages("feishu", msgs);
    Ok(Json(json!({})))
}

/// `POST /api/channels/{id}/webhook/verify-token` — body `{token}` →
/// `{ok: true}`. Stores the verify token used to validate the Meta
/// webhook handshake (in-memory only, never persisted).
pub async fn set_webhook_verify_token(
    State(state): State<AppState>,
    Path(id): Path<String>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    let token = body
        .get("token")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if !["messenger", "whatsapp"].contains(&id.as_str()) {
        return Err(ApiError::bad_request(
            "verify token chỉ dùng cho messenger/whatsapp",
        ));
    }
    state.channels.set_webhook_verify_token(&id, &token);
    Ok(Json(json!({ "ok": true, "id": id })))
}

// ---------------------------------------------------------------------------
// Generic channel operations: POST /api/channels/{id}/{operation}
//
// Each operation maps to a real platform API call. Body carries the
// operation's parameters as JSON. The channel must be connected.
// ---------------------------------------------------------------------------

/// `POST /api/channels/{id}/{operation}` — body varies per operation →
/// 200 `{ok: true, ...result}`.
///
/// Supported operations:
/// - telegram: send_photo, send_document, send_sticker, edit_message,
///   delete_message, get_chat_info, get_chat_members, pin_message,
///   unpin_message
/// - discord: send_embed, edit_message, delete_message, add_reaction,
///   remove_reaction, get_channel_info, get_guild_info, list_members
/// - messenger: send_image, send_quick_replies, send_buttons,
///   get_user_profile, set_typing
/// - slack: send_blocks, update_message, delete_message, list_channels,
///   get_user_info
/// - whatsapp: send_text
/// - line: send_text
/// - zalo: send_text
pub async fn channel_operation(
    State(state): State<AppState>,
    Path((id, operation)): Path<(String, String)>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    use super::super::channels as ch;

    let token = state
        .channels
        .channel_token(&id)
        .map_err(channel_error)?;
    let api = |channel: &str| state.channels.channel_api_base(channel);
    let req_str = |key: &str| {
        body.get(key)
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.trim().to_string())
    };
    let req_i64 = |key: &str| body.get(key).and_then(Value::as_i64);
    let op_err = |e: String| channel_error(ChannelError::upstream(e));

    let result: Value = match (id.as_str(), operation.as_str()) {
        // ---------------- Telegram ----------------
        ("telegram", "send_photo") => {
            let chat = req_str("chat_id").ok_or_else(|| ApiError::bad_request("chat_id is required"))?;
            let photo = req_str("photo").ok_or_else(|| ApiError::bad_request("photo is required"))?;
            let caption = req_str("caption");
            let mid = ch::telegram::send_photo(&api("telegram"), &token, &chat, &photo, caption.as_deref())
                .await
                .map_err(op_err)?;
            json!({ "message_id": mid })
        }
        ("telegram", "send_document") => {
            let chat = req_str("chat_id").ok_or_else(|| ApiError::bad_request("chat_id is required"))?;
            let doc = req_str("document").ok_or_else(|| ApiError::bad_request("document is required"))?;
            let caption = req_str("caption");
            let mid = ch::telegram::send_document(&api("telegram"), &token, &chat, &doc, caption.as_deref())
                .await
                .map_err(op_err)?;
            json!({ "message_id": mid })
        }
        ("telegram", "send_sticker") => {
            let chat = req_str("chat_id").ok_or_else(|| ApiError::bad_request("chat_id is required"))?;
            let sticker = req_str("sticker").ok_or_else(|| ApiError::bad_request("sticker is required"))?;
            let mid = ch::telegram::send_sticker(&api("telegram"), &token, &chat, &sticker)
                .await
                .map_err(op_err)?;
            json!({ "message_id": mid })
        }
        ("telegram", "edit_message") => {
            let chat = req_str("chat_id").ok_or_else(|| ApiError::bad_request("chat_id is required"))?;
            let mid = req_i64("message_id").ok_or_else(|| ApiError::bad_request("message_id is required"))?;
            let text = req_str("text").ok_or_else(|| ApiError::bad_request("text is required"))?;
            let new_mid = ch::telegram::edit_message(&api("telegram"), &token, &chat, mid, &text)
                .await
                .map_err(op_err)?;
            json!({ "message_id": new_mid })
        }
        ("telegram", "delete_message") => {
            let chat = req_str("chat_id").ok_or_else(|| ApiError::bad_request("chat_id is required"))?;
            let mid = req_i64("message_id").ok_or_else(|| ApiError::bad_request("message_id is required"))?;
            ch::telegram::delete_message(&api("telegram"), &token, &chat, mid)
                .await
                .map_err(op_err)?;
            json!({ "deleted": true })
        }
        ("telegram", "get_chat_info") => {
            let chat = req_str("chat_id").ok_or_else(|| ApiError::bad_request("chat_id is required"))?;
            let info = ch::telegram::get_chat_info(&api("telegram"), &token, &chat)
                .await
                .map_err(op_err)?;
            json!({ "id": info.id, "title": info.title, "type": info.kind })
        }
        ("telegram", "get_chat_members") => {
            let chat = req_str("chat_id").ok_or_else(|| ApiError::bad_request("chat_id is required"))?;
            let members = ch::telegram::get_chat_members(&api("telegram"), &token, &chat)
                .await
                .map_err(op_err)?;
            json!({ "members": members.iter().map(|m| json!({
                "user_id": m.user_id, "username": m.username,
                "first_name": m.first_name, "status": m.status,
            })).collect::<Vec<_>>() })
        }
        ("telegram", "pin_message") => {
            let chat = req_str("chat_id").ok_or_else(|| ApiError::bad_request("chat_id is required"))?;
            let mid = req_i64("message_id").ok_or_else(|| ApiError::bad_request("message_id is required"))?;
            ch::telegram::pin_message(&api("telegram"), &token, &chat, mid)
                .await
                .map_err(op_err)?;
            json!({ "pinned": true })
        }
        ("telegram", "unpin_message") => {
            let chat = req_str("chat_id").ok_or_else(|| ApiError::bad_request("chat_id is required"))?;
            let mid = req_i64("message_id");
            ch::telegram::unpin_message(&api("telegram"), &token, &chat, mid)
                .await
                .map_err(op_err)?;
            json!({ "unpinned": true })
        }
        // ---------------- Discord ----------------
        ("discord", "send_embed") => {
            let channel = req_str("channel_id").ok_or_else(|| ApiError::bad_request("channel_id is required"))?;
            let title = req_str("title").unwrap_or_default();
            let desc = req_str("description").unwrap_or_default();
            let color = req_i64("color");
            let mid = ch::discord::send_embed(&api("discord"), &token, &channel, &title, &desc, color)
                .await
                .map_err(op_err)?;
            json!({ "message_id": mid })
        }
        ("discord", "edit_message") => {
            let channel = req_str("channel_id").ok_or_else(|| ApiError::bad_request("channel_id is required"))?;
            let mid = req_str("message_id").ok_or_else(|| ApiError::bad_request("message_id is required"))?;
            let text = req_str("text").ok_or_else(|| ApiError::bad_request("text is required"))?;
            let new_mid = ch::discord::edit_message(&api("discord"), &token, &channel, &mid, &text)
                .await
                .map_err(op_err)?;
            json!({ "message_id": new_mid })
        }
        ("discord", "delete_message") => {
            let channel = req_str("channel_id").ok_or_else(|| ApiError::bad_request("channel_id is required"))?;
            let mid = req_str("message_id").ok_or_else(|| ApiError::bad_request("message_id is required"))?;
            ch::discord::delete_message(&api("discord"), &token, &channel, &mid)
                .await
                .map_err(op_err)?;
            json!({ "deleted": true })
        }
        ("discord", "add_reaction") => {
            let channel = req_str("channel_id").ok_or_else(|| ApiError::bad_request("channel_id is required"))?;
            let mid = req_str("message_id").ok_or_else(|| ApiError::bad_request("message_id is required"))?;
            let emoji = req_str("emoji").ok_or_else(|| ApiError::bad_request("emoji is required"))?;
            ch::discord::add_reaction(&api("discord"), &token, &channel, &mid, &emoji)
                .await
                .map_err(op_err)?;
            json!({ "reacted": true })
        }
        ("discord", "remove_reaction") => {
            let channel = req_str("channel_id").ok_or_else(|| ApiError::bad_request("channel_id is required"))?;
            let mid = req_str("message_id").ok_or_else(|| ApiError::bad_request("message_id is required"))?;
            let emoji = req_str("emoji").ok_or_else(|| ApiError::bad_request("emoji is required"))?;
            ch::discord::remove_reaction(&api("discord"), &token, &channel, &mid, &emoji)
                .await
                .map_err(op_err)?;
            json!({ "removed": true })
        }
        ("discord", "get_channel_info") => {
            let channel = req_str("channel_id").ok_or_else(|| ApiError::bad_request("channel_id is required"))?;
            let info = ch::discord::get_channel_info(&api("discord"), &token, &channel)
                .await
                .map_err(op_err)?;
            json!({ "id": info.id, "name": info.name, "type": info.kind, "guild_id": info.guild_id })
        }
        ("discord", "get_guild_info") => {
            let guild = req_str("guild_id").ok_or_else(|| ApiError::bad_request("guild_id is required"))?;
            let info = ch::discord::get_guild_info(&api("discord"), &token, &guild)
                .await
                .map_err(op_err)?;
            json!({ "id": info.id, "name": info.name, "member_count": info.member_count })
        }
        ("discord", "list_members") => {
            let guild = req_str("guild_id").ok_or_else(|| ApiError::bad_request("guild_id is required"))?;
            let members = ch::discord::list_members(&api("discord"), &token, &guild)
                .await
                .map_err(op_err)?;
            json!({ "members": members.iter().map(|m| json!({
                "user_id": m.user_id, "username": m.username, "nick": m.nick,
            })).collect::<Vec<_>>() })
        }
        // ---------------- Messenger ----------------
        ("messenger", "send_image") => {
            let psid = req_str("psid").ok_or_else(|| ApiError::bad_request("psid is required"))?;
            let url = req_str("image_url").ok_or_else(|| ApiError::bad_request("image_url is required"))?;
            let mid = ch::messenger::send_image(&api("messenger"), &token, &psid, &url)
                .await
                .map_err(op_err)?;
            json!({ "message_id": mid })
        }
        ("messenger", "send_quick_replies") => {
            let psid = req_str("psid").ok_or_else(|| ApiError::bad_request("psid is required"))?;
            let text = req_str("text").ok_or_else(|| ApiError::bad_request("text is required"))?;
            let buttons: Vec<(String, String)> = body
                .get("buttons")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|b| {
                            let t = b.get("title")?.as_str()?.to_string();
                            let p = b.get("payload")?.as_str()?.to_string();
                            Some((t, p))
                        })
                        .collect()
                })
                .unwrap_or_default();
            if buttons.is_empty() {
                return Err(ApiError::bad_request("buttons (array of {title, payload}) is required"));
            }
            let mid = ch::messenger::send_quick_replies(&api("messenger"), &token, &psid, &text, &buttons)
                .await
                .map_err(op_err)?;
            json!({ "message_id": mid })
        }
        ("messenger", "send_buttons") => {
            let psid = req_str("psid").ok_or_else(|| ApiError::bad_request("psid is required"))?;
            let title = req_str("title").ok_or_else(|| ApiError::bad_request("title is required"))?;
            let buttons: Vec<(String, String)> = body
                .get("buttons")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|b| {
                            let t = b.get("title")?.as_str()?.to_string();
                            let p = b.get("payload")?.as_str()?.to_string();
                            Some((t, p))
                        })
                        .collect()
                })
                .unwrap_or_default();
            if buttons.is_empty() {
                return Err(ApiError::bad_request("buttons (array of {title, payload}) is required"));
            }
            let mid = ch::messenger::send_buttons(&api("messenger"), &token, &psid, &title, &buttons)
                .await
                .map_err(op_err)?;
            json!({ "message_id": mid })
        }
        ("messenger", "get_user_profile") => {
            let psid = req_str("psid").ok_or_else(|| ApiError::bad_request("psid is required"))?;
            let p = ch::messenger::get_user_profile(&api("messenger"), &token, &psid)
                .await
                .map_err(op_err)?;
            json!({ "psid": p.psid, "first_name": p.first_name, "last_name": p.last_name, "profile_pic": p.profile_pic })
        }
        ("messenger", "set_typing") => {
            let psid = req_str("psid").ok_or_else(|| ApiError::bad_request("psid is required"))?;
            let action = req_str("action").unwrap_or_else(|| "typing_on".to_string());
            ch::messenger::set_typing(&api("messenger"), &token, &psid, &action)
                .await
                .map_err(op_err)?;
            json!({ "ok": true })
        }
        // ---------------- Slack ----------------
        ("slack", "send_blocks") => {
            let channel = req_str("channel").ok_or_else(|| ApiError::bad_request("channel is required"))?;
            let text = req_str("text").unwrap_or_else(|| " ".to_string());
            let blocks = body.get("blocks").cloned();
            let ts = ch::slack::send_blocks(&api("slack"), &token, &channel, &text, blocks.as_ref())
                .await
                .map_err(op_err)?;
            json!({ "ts": ts })
        }
        ("slack", "update_message") => {
            let channel = req_str("channel").ok_or_else(|| ApiError::bad_request("channel is required"))?;
            let ts = req_str("ts").ok_or_else(|| ApiError::bad_request("ts is required"))?;
            let text = req_str("text").ok_or_else(|| ApiError::bad_request("text is required"))?;
            let new_ts = ch::slack::update_message(&api("slack"), &token, &channel, &ts, &text)
                .await
                .map_err(op_err)?;
            json!({ "ts": new_ts })
        }
        ("slack", "delete_message") => {
            let channel = req_str("channel").ok_or_else(|| ApiError::bad_request("channel is required"))?;
            let ts = req_str("ts").ok_or_else(|| ApiError::bad_request("ts is required"))?;
            ch::slack::delete_message(&api("slack"), &token, &channel, &ts)
                .await
                .map_err(op_err)?;
            json!({ "deleted": true })
        }
        ("slack", "list_channels") => {
            let channels = ch::slack::list_channels(&api("slack"), &token)
                .await
                .map_err(op_err)?;
            json!({ "channels": channels.iter().map(|c| json!({
                "id": c.id, "name": c.name, "is_private": c.is_private,
            })).collect::<Vec<_>>() })
        }
        ("slack", "get_user_info") => {
            let user = req_str("user_id").ok_or_else(|| ApiError::bad_request("user_id is required"))?;
            let u = ch::slack::get_user_info(&api("slack"), &token, &user)
                .await
                .map_err(op_err)?;
            json!({ "id": u.id, "name": u.name, "real_name": u.real_name })
        }
        // ---------------- WhatsApp / LINE / Zalo (send_text) ----------------
        ("whatsapp", "send_text") => {
            let to = req_str("to").ok_or_else(|| ApiError::bad_request("to is required"))?;
            let text = req_str("text").ok_or_else(|| ApiError::bad_request("text is required"))?;
            let mid = ch::whatsapp::send_text(&api("whatsapp"), &token, &to, &text)
                .await
                .map_err(op_err)?;
            json!({ "message_id": mid })
        }
        ("line", "send_text") => {
            let to = req_str("to").ok_or_else(|| ApiError::bad_request("to is required"))?;
            let text = req_str("text").ok_or_else(|| ApiError::bad_request("text is required"))?;
            ch::line::send_text(&api("line"), &token, &to, &text)
                .await
                .map_err(op_err)?;
            json!({ "sent": true })
        }
        ("zalo", "send_text") => {
            let user = req_str("user_id").ok_or_else(|| ApiError::bad_request("user_id is required"))?;
            let text = req_str("text").ok_or_else(|| ApiError::bad_request("text is required"))?;
            let mid = ch::zalo::send_text(&api("zalo"), &token, &user, &text)
                .await
                .map_err(op_err)?;
            json!({ "message_id": mid })
        }
        _ => {
            return Err(ApiError::bad_request(format!(
                "unknown operation '{operation}' for channel '{id}'"
            )))
        }
    };

    Ok(Json(json!({ "ok": true, "id": id, "operation": operation, "result": result })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::state::ChannelRegistry;
    use axum::http::HeaderValue;

    fn headers_with(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.insert(
                axum::http::HeaderName::from_bytes(k.as_bytes()).unwrap(),
                HeaderValue::from_str(v).unwrap(),
            );
        }
        // Webhook deliveries always carry a JSON content type.
        h.insert(
            axum::http::header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        h
    }

    fn meta_sig_header(secret: &str, body: &[u8]) -> String {
        let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
        mac.update(body);
        let hex: String = mac
            .finalize()
            .into_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        format!("sha256={hex}")
    }

    fn line_sig_header(secret: &str, body: &[u8]) -> String {
        let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
        mac.update(body);
        base64::engine::general_purpose::STANDARD.encode(mac.finalize().into_bytes())
    }

    #[test]
    fn meta_signature_verifies_and_rejects() {
        let secret = "test-meta-app-secret";
        let body = br#"{"object":"page","entry":[]}"#;
        let json: Value = serde_json::from_slice(body).unwrap();
        let good = headers_with(&[("x-hub-signature-256", &meta_sig_header(secret, body))]);
        assert!(verify_webhook_signature(WebhookScheme::Meta, &good, body, secret, &json).is_ok());
        // Wrong secret.
        assert!(verify_webhook_signature(WebhookScheme::Meta, &good, body, "wrong", &json).is_err());
        // Tampered body.
        assert!(verify_webhook_signature(
            WebhookScheme::Meta,
            &good,
            b"tampered",
            secret,
            &json
        )
        .is_err());
        // Missing header.
        assert!(verify_webhook_signature(
            WebhookScheme::Meta,
            &headers_with(&[]),
            body,
            secret,
            &json
        )
        .is_err());
        // Malformed prefix.
        let bad = headers_with(&[("x-hub-signature-256", "deadbeef")]);
        assert!(verify_webhook_signature(WebhookScheme::Meta, &bad, body, secret, &json).is_err());
    }

    #[test]
    fn line_signature_verifies_and_rejects() {
        let secret = "test-line-channel-secret";
        let body = br#"{"events":[]}"#;
        let json: Value = serde_json::from_slice(body).unwrap();
        let good = headers_with(&[("x-line-signature", &line_sig_header(secret, body))]);
        assert!(verify_webhook_signature(WebhookScheme::Line, &good, body, secret, &json).is_ok());
        assert!(verify_webhook_signature(WebhookScheme::Line, &good, body, "wrong", &json).is_err());
        assert!(verify_webhook_signature(
            WebhookScheme::Line,
            &good,
            b"tampered",
            secret,
            &json
        )
        .is_err());
        assert!(verify_webhook_signature(
            WebhookScheme::Line,
            &headers_with(&[]),
            body,
            secret,
            &json
        )
        .is_err());
    }

    #[test]
    fn zalo_signature_verifies_and_rejects() {
        let secret = "test-zalo-app-secret";
        let body = br#"{"app_id":"12345","event_name":"user_send_text","timestamp":"1700000000000"}"#;
        let json: Value = serde_json::from_slice(body).unwrap();
        let input = format!(
            "12345{}1700000000000{secret}",
            String::from_utf8_lossy(body)
        );
        let digest = Sha256::digest(input.as_bytes());
        let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        let good = headers_with(&[("x-zevent-signature", &format!("mac={hex}"))]);
        assert!(verify_webhook_signature(WebhookScheme::Zalo, &good, body, secret, &json).is_ok());
        assert!(verify_webhook_signature(WebhookScheme::Zalo, &good, body, "wrong", &json).is_err());
        assert!(verify_webhook_signature(
            WebhookScheme::Zalo,
            &good,
            b"tampered",
            secret,
            &json
        )
        .is_err());
        assert!(verify_webhook_signature(
            WebhookScheme::Zalo,
            &headers_with(&[]),
            body,
            secret,
            &json
        )
        .is_err());
    }

    #[test]
    fn webhook_without_secret_warns_and_accepts() {
        use crate::server::channels::FileChannelRegistry;
        let dir = tempfile::tempdir().unwrap();
        let reg = FileChannelRegistry::with_base_dir(dir.path().to_path_buf());
        // No app secret stored for messenger → warn + accept path.
        assert!(reg.webhook_app_secret("messenger").is_none());
        let body = br#"{"object":"page"}"#;
        let map =
            verified_webhook_body("messenger", WebhookScheme::Meta, &reg, &headers_with(&[]), body)
                .expect("no-secret webhooks stay accepted (backward compat)");
        assert_eq!(map.get("object").and_then(Value::as_str), Some("page"));
    }

    #[test]
    fn webhook_with_secret_enforces_signature() {
        use crate::server::channels::FileChannelRegistry;
        let dir = tempfile::tempdir().unwrap();
        let reg = FileChannelRegistry::with_base_dir(dir.path().to_path_buf());
        reg.save_messenger_oauth_config("app-id-1", "s3cr3t").unwrap();
        assert_eq!(
            reg.webhook_app_secret("messenger").as_deref(),
            Some("s3cr3t")
        );
        let body = br#"{"object":"page"}"#;
        // Missing signature → 401.
        let err =
            verified_webhook_body("messenger", WebhookScheme::Meta, &reg, &headers_with(&[]), body)
                .unwrap_err();
        assert_eq!(err.status(), StatusCode::UNAUTHORIZED);
        // Valid signature → accepted.
        let good = headers_with(&[("x-hub-signature-256", &meta_sig_header("s3cr3t", body))]);
        let map = verified_webhook_body("messenger", WebhookScheme::Meta, &reg, &good, body)
            .expect("valid signature must be accepted");
        assert_eq!(map.get("object").and_then(Value::as_str), Some("page"));
        // WhatsApp shares the Meta app secret.
        assert_eq!(
            reg.webhook_app_secret("whatsapp").as_deref(),
            Some("s3cr3t")
        );
    }

    #[test]
    fn messenger_oauth_config_body_debug_redacts_secret() {
        let body = MessengerOAuthConfigBody {
            app_id: "app-1".to_string(),
            app_secret: "shh-fb-app-secret".to_string(),
        };
        let dbg = format!("{body:?}");
        assert!(!dbg.contains("shh-fb-app-secret"), "secret leaked: {dbg}");
        assert!(dbg.contains("app-1"), "non-secret field should print: {dbg}");
        assert!(dbg.contains("<redacted>"));
    }
}

// ---------------------------------------------------------------------------
// Risk-ack route tests (BBP P2)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod risk_ack_route_tests {
    use super::*;
    use crate::server::{
        channels::{adapter::AdapterRegistry, FileChannelRegistry},
        defaults::{
            EmptyToolRegistry, GithubUpdater, MemoryStorage, NoHarness, StaticProviderRegistry,
        },
        state::TurnLocks,
    };
    use std::{
        collections::VecDeque,
        sync::{Arc, Mutex},
        time::Instant,
    };

    fn make_state(boom_home: &std::path::Path) -> AppState {
        AppState {
            harness: Arc::new(NoHarness),
            tools: Arc::new(EmptyToolRegistry),
            providers: Arc::new(StaticProviderRegistry::default()),
            storage: Arc::new(MemoryStorage::new()),
            updater: Arc::new(GithubUpdater::new("test")),
            channels: Arc::new(FileChannelRegistry::with_base_dir(boom_home.to_path_buf())),
            channel_adapters: Arc::new(AdapterRegistry::new()),
            version: "test".to_string(),
            start: Instant::now(),
            skills_dir: None,
            log: Arc::new(Mutex::new(VecDeque::new())),
            turn: Arc::new(TurnLocks::new()),
            pool: Arc::new(crate::server::turn_pool::TurnPool::new()),
            daemon_wired: false,
            api_port: 18080,
            instance_id: "test-instance".to_string(),
            mcp: boom_mcp::McpManager::new(),
            tickets: Arc::new(crate::server::tickets::TicketStore::in_memory()),
        }
    }

    fn body(value: Value) -> JsonBody {
        match value {
            Value::Object(map) => JsonBody(map),
            _ => panic!("body must be an object"),
        }
    }

    #[tokio::test]
    async fn risk_ack_route_persists_and_row_reflects_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = make_state(dir.path());

        let resp = set_channel_risk_ack(
            State(state.clone()),
            Path("whatsapp-personal".to_string()),
            body(json!({ "acknowledged": true })),
        )
        .await
        .expect("risk-ack succeeds for whatsapp-personal");
        let row = resp.0;
        assert_eq!(row["ok"], true);
        assert_eq!(row["id"], "whatsapp-personal");
        assert_eq!(row["name"], "WhatsApp Personal");
        assert_eq!(row["risk_acknowledged"], true);
        assert!(row["risk_acknowledged_at"].is_string());
        assert_eq!(row["supported"], true);
        // The registry (and its on-disk file) reflect the ack.
        assert!(state.channels.risk_ack("whatsapp-personal").acknowledged);
        assert!(
            dir.path()
                .join("channels")
                .join("whatsapp-personal.json")
                .is_file(),
            "ack created the channel config file"
        );

        // Revoking flips the row back.
        let resp = set_channel_risk_ack(
            State(state.clone()),
            Path("whatsapp-personal".to_string()),
            body(json!({ "acknowledged": false })),
        )
        .await
        .expect("revoke succeeds");
        assert_eq!(resp.0["risk_acknowledged"], false);
        assert!(!state.channels.risk_ack("whatsapp-personal").acknowledged);
    }

    #[test]
    fn channel_rows_carry_additive_capabilities_field() {
        // BBP P7: rows expose the declared capabilities (registry
        // v2 first, builtin table as fallback), null when neither
        // knows the id. Additive only — the pre-existing fields
        // are all still present.
        let dir = tempfile::tempdir().expect("tempdir");
        let state = make_state(dir.path());

        let row = channel_row(&state, "telegram");
        assert_eq!(row["id"], "telegram");
        assert!(row["status"].is_string());
        let caps = &row["capabilities"];
        assert_eq!(caps["max_text_len"], 4096);
        assert_eq!(caps["segments"]["text"], "native");
        assert_eq!(caps["typing"], true);

        let row = whatsapp_personal_row(&state);
        assert_eq!(row["id"], "whatsapp-personal");
        let caps = &row["capabilities"];
        assert!(caps.is_object(), "whatsapp-personal caps: {caps}");
        assert_eq!(caps["reply_window"], Value::Null);
        assert_eq!(caps["pacing"]["min_interval_ms"], 1200);

        // An id neither registry nor table knows → null, row
        // itself still renders.
        let row = channel_row(&state, "no-such-channel");
        assert_eq!(row["capabilities"], Value::Null);
    }

    #[tokio::test]
    async fn risk_ack_route_unknown_channel_is_404() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = make_state(dir.path());
        let err = set_channel_risk_ack(
            State(state),
            Path("no-such-channel".to_string()),
            body(json!({ "acknowledged": true })),
        )
        .await
        .expect_err("unknown channel must fail");
        // The same 404 the binding route gives for an unknown id.
        assert_eq!(err.status.as_u16(), 404);
    }

    #[tokio::test]
    async fn risk_ack_route_rejects_non_boolean_acknowledged() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = make_state(dir.path());
        let err = set_channel_risk_ack(
            State(state),
            Path("whatsapp-personal".to_string()),
            body(json!({ "acknowledged": "yes" })),
        )
        .await
        .expect_err("non-boolean must fail");
        assert_eq!(err.status.as_u16(), 400);
    }
}

// ---------------------------------------------------------------------------
// Bridge-personal rows + FB setup route tests (BBP P6)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod bridge_personal_row_tests {
    use super::*;
    use crate::server::{
        channels::{adapter::AdapterRegistry, FileChannelRegistry},
        defaults::{
            EmptyToolRegistry, GithubUpdater, MemoryStorage, NoHarness,
            StaticProviderRegistry,
        },
        state::TurnLocks,
    };
    use std::{
        collections::VecDeque,
        sync::{Arc, Mutex},
        time::Instant,
    };

    fn make_state(boom_home: &std::path::Path) -> AppState {
        AppState {
            harness: Arc::new(NoHarness),
            tools: Arc::new(EmptyToolRegistry),
            providers: Arc::new(StaticProviderRegistry::default()),
            storage: Arc::new(MemoryStorage::new()),
            updater: Arc::new(GithubUpdater::new("test")),
            channels: Arc::new(FileChannelRegistry::with_base_dir(boom_home.to_path_buf())),
            channel_adapters: Arc::new(AdapterRegistry::new()),
            version: "test".to_string(),
            start: Instant::now(),
            skills_dir: None,
            log: Arc::new(Mutex::new(VecDeque::new())),
            turn: Arc::new(TurnLocks::new()),
            pool: Arc::new(crate::server::turn_pool::TurnPool::new()),
            daemon_wired: false,
            api_port: 18080,
            instance_id: "test-instance".to_string(),
            mcp: boom_mcp::McpManager::new(),
            tickets: Arc::new(crate::server::tickets::TicketStore::in_memory()),
        }
    }

    fn body(value: Value) -> JsonBody {
        match value {
            Value::Object(map) => JsonBody(map),
            _ => panic!("body must be an object"),
        }
    }

    fn row_for<'a>(list: &'a Value, id: &str) -> &'a Value {
        list["channels"]
            .as_array()
            .expect("channels array")
            .iter()
            .find(|c| c["id"] == id)
            .unwrap_or_else(|| panic!("row {id} missing from GET /api/channels"))
    }

    #[tokio::test]
    async fn list_channels_includes_zalo_and_facebook_rows() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = make_state(dir.path());
        let list = list_channels(State(state)).await.0;

        let zalo = row_for(&list, "zalo-personal");
        assert_eq!(zalo["name"], "Zalo Personal");
        assert_eq!(zalo["status"], "not-configured");
        assert_eq!(zalo["supported"], true);
        assert_eq!(zalo["unofficial"], true);
        assert_eq!(zalo["world"], "personal");
        assert_eq!(zalo["default_port"], 17890);
        assert_eq!(zalo["bot_id"], Value::Null);
        assert_eq!(zalo["auto_reply"], false);

        let fb = row_for(&list, "facebook-personal");
        assert_eq!(fb["name"], "Facebook Personal");
        assert_eq!(fb["status"], "not-configured");
        assert_eq!(fb["supported"], true);
        assert_eq!(fb["unofficial"], true);
        assert_eq!(fb["world"], "personal");
        // The FB manifest declares no fixed port.
        assert_eq!(fb["default_port"], Value::Null);

        // Neither row ever reports the WhatsApp risk-gate state,
        // and no row id is duplicated.
        let rows = list["channels"].as_array().expect("channels array");
        for id in ["zalo-personal", "facebook-personal"] {
            assert_eq!(rows.iter().filter(|c| c["id"] == id).count(), 1);
        }
        assert!(
            rows.iter()
                .all(|c| c["id"] == "whatsapp-personal" || c["status"] != "risk_ack_required"),
            "only whatsapp-personal may be risk_ack_required: {list}"
        );
        assert_eq!(list["count"], rows.len());
    }

    #[tokio::test]
    async fn bridge_personal_rows_carry_capabilities() {
        // BBP P7 parity: like the whatsapp-personal row, the
        // zalo-personal and facebook-personal rows must carry the
        // declared capabilities object (registry v2 first, builtin
        // §5.2 table as fallback) — without it the desktop can never
        // render capability chips for these ids. Regression: the
        // shared `bridge_personal_row` helper omitted the field
        // while `whatsapp_personal_row` included it.
        use crate::server::channels::model::builtin_capabilities;

        let dir = tempfile::tempdir().expect("tempdir");
        let state = make_state(dir.path());
        let list = list_channels(State(state)).await.0;

        for id in ["whatsapp-personal", "zalo-personal", "facebook-personal"] {
            let row = row_for(&list, id);
            let caps = &row["capabilities"];
            assert!(
                caps.is_object(),
                "{id} capabilities must be an object: {row}"
            );
            let expected = serde_json::to_value(
                builtin_capabilities(id).expect("builtin capability table"),
            )
            .expect("caps serialize");
            assert_eq!(
                *caps, expected,
                "{id} capabilities must resolve to the builtin table"
            );
        }
        // Spot-check distinguishing fields of the bridge tables.
        assert_eq!(
            row_for(&list, "zalo-personal")["capabilities"]["max_text_len"],
            4000
        );
        assert_eq!(
            row_for(&list, "whatsapp-personal")["capabilities"]["pacing"]
                ["min_interval_ms"],
            1200
        );
    }

    #[tokio::test]
    async fn facebook_setup_creates_config_and_binding_and_risk_ack_detour_still_works() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = make_state(dir.path());

        // Setup with no binding: creates the stored channel only.
        let resp = facebook_personal_setup(
            State(state.clone()),
            body(json!({ "bot_id": null, "auto_reply": false })),
        )
        .await
        .expect("setup succeeds");
        assert_eq!(resp.0["ok"], true);
        assert_eq!(resp.0["id"], "facebook-personal");
        assert_eq!(resp.0["status"], "not-configured");
        // Setup records NO risk acknowledgement (FB has no gate).
        assert_eq!(resp.0["risk_acknowledged"], false);
        let path = dir
            .path()
            .join("channels")
            .join("facebook-personal.json");
        assert!(path.is_file(), "setup created the channel config file");
        let raw: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read config"))
                .expect("config JSON");
        assert_eq!(raw["token"], "pending-login");

        // Setup with a binding writes bot_id + auto_reply.
        let resp = facebook_personal_setup(
            State(state.clone()),
            body(json!({ "bot_id": "bot1", "auto_reply": true })),
        )
        .await
        .expect("setup with binding succeeds");
        assert_eq!(resp.0["ok"], true);
        assert_eq!(resp.0["bot_id"], "bot1");
        assert_eq!(resp.0["auto_reply"], true);
        let binding = state.channels.binding("facebook-personal");
        assert_eq!(binding.bot_id.as_deref(), Some("bot1"));
        assert!(binding.auto_reply);
        // The placeholder credential survived the binding write.
        let raw: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read config"))
                .expect("config JSON");
        assert_eq!(raw["token"], "pending-login");
        assert_eq!(raw["bot_id"], "bot1");

        // The old risk-ack detour keeps working afterwards: the
        // generic route records the ack and the FB row reflects it —
        // but the FB row's status is STILL never risk_ack_required.
        let resp = set_channel_risk_ack(
            State(state.clone()),
            Path("facebook-personal".to_string()),
            body(json!({ "acknowledged": true })),
        )
        .await
        .expect("risk-ack route still works for facebook-personal");
        assert_eq!(resp.0["ok"], true);
        assert_eq!(resp.0["risk_acknowledged"], true);
        assert_ne!(resp.0["status"], "risk_ack_required");
        assert!(state.channels.risk_ack("facebook-personal").acknowledged);
    }

    #[tokio::test]
    async fn facebook_setup_rejects_bad_body_types() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = make_state(dir.path());
        let err = facebook_personal_setup(
            State(state.clone()),
            body(json!({ "bot_id": 42, "auto_reply": false })),
        )
        .await
        .expect_err("non-string bot_id must fail");
        assert_eq!(err.status.as_u16(), 400);
        let err = facebook_personal_setup(
            State(state),
            body(json!({ "bot_id": null, "auto_reply": "yes" })),
        )
        .await
        .expect_err("non-boolean auto_reply must fail");
        assert_eq!(err.status.as_u16(), 400);
    }
}

// ---------------------------------------------------------------------------
// Feishu webhook route tests (fail-closed ingress)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod feishu_webhook_route_tests {
    use super::*;
    use crate::server::{
        channels::{adapter::AdapterRegistry, feishu as feishu_mod, FileChannelRegistry},
        defaults::{
            EmptyToolRegistry, GithubUpdater, MemoryStorage, NoHarness, StaticProviderRegistry,
        },
        state::TurnLocks,
    };
    use std::{
        collections::VecDeque,
        sync::{Arc, Mutex},
        time::Instant,
    };

    fn make_state(boom_home: &std::path::Path) -> AppState {
        AppState {
            harness: Arc::new(NoHarness),
            tools: Arc::new(EmptyToolRegistry),
            providers: Arc::new(StaticProviderRegistry::default()),
            storage: Arc::new(MemoryStorage::new()),
            updater: Arc::new(GithubUpdater::new("test")),
            channels: Arc::new(FileChannelRegistry::with_base_dir(boom_home.to_path_buf())),
            channel_adapters: Arc::new(AdapterRegistry::new()),
            version: "test".to_string(),
            start: Instant::now(),
            skills_dir: None,
            log: Arc::new(Mutex::new(VecDeque::new())),
            turn: Arc::new(TurnLocks::new()),
            pool: Arc::new(crate::server::turn_pool::TurnPool::new()),
            daemon_wired: false,
            api_port: 18080,
            instance_id: "test-instance".to_string(),
            mcp: boom_mcp::McpManager::new(),
            tickets: Arc::new(crate::server::tickets::TicketStore::in_memory()),
        }
    }

    /// Write a connected feishu channel file with the given secrets.
    fn write_feishu_config(dir: &std::path::Path, secrets: Value) {
        let channels_dir = dir.join("channels");
        std::fs::create_dir_all(&channels_dir).expect("channels dir");
        std::fs::write(
            channels_dir.join("feishu.json"),
            serde_json::json!({
                "token": "app-secret-1",
                "bot_username": "Boomi",
                "connected_at": "2026-11-02T00:00:00",
                "secrets": secrets,
            })
            .to_string(),
        )
        .expect("write feishu config");
    }

    fn text_event(message_id: &str, token: &str) -> String {
        serde_json::json!({
            "schema": "2.0",
            "header": {
                "event_id": format!("ev-{message_id}"),
                "event_type": "im.message.receive_v1",
                "create_time": "1729000000000",
                "token": token,
                "app_id": "cli_test_app",
                "tenant_key": "t1"
            },
            "event": {
                "sender": {
                    "sender_id": {"open_id": "ou_user1"},
                    "sender_type": "user",
                    "tenant_key": "t1"
                },
                "message": {
                    "message_id": message_id,
                    "chat_id": "oc_group1",
                    "chat_type": "group",
                    "message_type": "text",
                    "content": "{\"text\":\"hello feishu\"}",
                    "mentions": []
                }
            }
        })
        .to_string()
    }

    async fn receive(
        state: &AppState,
        headers: HeaderMap,
        raw: String,
    ) -> Result<Json<Value>, ApiError> {
        feishu_webhook_receive(
            State(state.clone()),
            headers,
            Bytes::from(raw),
        )
        .await
    }

    #[tokio::test]
    async fn feishu_challenge_echoes_with_correct_token_only() {
        let dir = tempfile::tempdir().expect("tempdir");
        write_feishu_config(
            dir.path(),
            json!({ "app_id": "cli_test_app", "verification_token": "verify-token-1" }),
        );
        let state = make_state(dir.path());
        let challenge = r#"{"challenge":"abc-123","token":"verify-token-1","type":"url_verification"}"#;

        let resp = receive(&state, HeaderMap::new(), challenge.to_string())
            .await
            .expect("challenge accepted");
        assert_eq!(resp.0, json!({ "challenge": "abc-123" }));

        // Wrong token → rejected, no challenge leaked.
        let bad = r#"{"challenge":"abc-123","token":"WRONG","type":"url_verification"}"#;
        let err = receive(&state, HeaderMap::new(), bad.to_string())
            .await
            .expect_err("wrong token must be rejected");
        assert_eq!(err.status.as_u16(), 401);
    }

    #[tokio::test]
    async fn feishu_webhook_without_stored_token_is_fail_closed() {
        let dir = tempfile::tempdir().expect("tempdir");
        // Connected, but NO verification token stored (the legacy
        // composite connect state): the webhook must stay closed.
        write_feishu_config(dir.path(), json!({ "app_id": "cli_test_app" }));
        let state = make_state(dir.path());
        let err = receive(
            &state,
            HeaderMap::new(),
            text_event("om_notoken", "verify-token-1"),
        )
        .await
        .expect_err("missing stored token must reject");
        assert_eq!(err.status.as_u16(), 401);
        let msgs = state
            .channels
            .poll_updates("feishu", None, None)
            .await
            .expect("poll");
        assert!(msgs.is_empty(), "nothing may be queued");
    }

    #[tokio::test]
    async fn feishu_event_wrong_token_rejected_and_valid_event_queued() {
        let dir = tempfile::tempdir().expect("tempdir");
        write_feishu_config(
            dir.path(),
            json!({ "app_id": "cli_test_app", "verification_token": "verify-token-1" }),
        );
        let state = make_state(dir.path());

        let err = receive(
            &state,
            HeaderMap::new(),
            text_event("om_wrongtok", "WRONG"),
        )
        .await
        .expect_err("wrong token must be rejected");
        assert_eq!(err.status.as_u16(), 401);
        let msgs = state
            .channels
            .poll_updates("feishu", None, None)
            .await
            .expect("poll");
        assert!(msgs.is_empty(), "rejected event must not be queued");

        let resp = receive(
            &state,
            HeaderMap::new(),
            text_event("om_good1", "verify-token-1"),
        )
        .await
        .expect("valid event accepted");
        assert_eq!(resp.0, json!({}));
        let msgs = state
            .channels
            .poll_updates("feishu", None, None)
            .await
            .expect("poll drains the queue");
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].id, "om_good1");
        assert_eq!(msgs[0].chat_id, "oc_group1");
        assert_eq!(msgs[0].text, "hello feishu");

        // Redelivery of the same message_id is deduplicated.
        let _ = receive(
            &state,
            HeaderMap::new(),
            text_event("om_good1", "verify-token-1"),
        )
        .await
        .expect("redelivery accepted");
        let msgs = state
            .channels
            .poll_updates("feishu", None, None)
            .await
            .expect("poll");
        assert!(msgs.is_empty(), "redelivery must not queue twice");
    }

    #[tokio::test]
    async fn feishu_encrypted_event_is_decrypted_and_queued() {
        use base64::Engine as _;
        use sha2::{Digest, Sha256};
        let dir = tempfile::tempdir().expect("tempdir");
        write_feishu_config(
            dir.path(),
            json!({
                "app_id": "cli_test_app",
                "verification_token": "verify-token-1",
                "encrypt_key": "route-encrypt-key",
            }),
        );
        let state = make_state(dir.path());

        let sealed = feishu_mod::aes256_cbc_encrypt(
            "route-encrypt-key",
            &[3u8; 16],
            text_event("om_enc1", "verify-token-1").as_bytes(),
        );
        let raw = json!({
            "encrypt": base64::engine::general_purpose::STANDARD.encode(&sealed),
        })
        .to_string();
        let timestamp = "1729000000";
        let nonce = "route-nonce";
        let mut hasher = Sha256::new();
        hasher.update(timestamp.as_bytes());
        hasher.update(nonce.as_bytes());
        hasher.update(b"route-encrypt-key");
        hasher.update(raw.as_bytes());
        let signature = hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        let mut headers = HeaderMap::new();
        headers.insert("x-lark-request-timestamp", timestamp.parse().unwrap());
        headers.insert("x-lark-request-nonce", nonce.parse().unwrap());
        headers.insert("x-lark-signature", signature.parse().unwrap());

        let resp = receive(&state, headers, raw.clone())
            .await
            .expect("encrypted event accepted");
        assert_eq!(resp.0, json!({}));
        let msgs = state
            .channels
            .poll_updates("feishu", None, None)
            .await
            .expect("poll");
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].id, "om_enc1");

        // A bad signature → 401 and nothing queued.
        let mut bad_headers = HeaderMap::new();
        bad_headers.insert("x-lark-request-timestamp", timestamp.parse().unwrap());
        bad_headers.insert("x-lark-request-nonce", nonce.parse().unwrap());
        bad_headers.insert(
            "x-lark-signature",
            "0000000000000000000000000000000000000000000000000000000000000000"
                .parse()
                .unwrap(),
        );
        let err = receive(&state, bad_headers, raw)
            .await
            .expect_err("bad signature must be rejected");
        assert_eq!(err.status.as_u16(), 401);
        let msgs = state
            .channels
            .poll_updates("feishu", None, None)
            .await
            .expect("poll");
        assert!(msgs.is_empty(), "rejected payload must not be queued");
    }

    #[tokio::test]
    async fn feishu_plaintext_rejected_when_encrypt_key_configured() {
        let dir = tempfile::tempdir().expect("tempdir");
        // Encrypt Key configured: the user opted into encryption, so
        // a plaintext body must be rejected even with a valid
        // verification token — no downgrade to token-only checks.
        write_feishu_config(
            dir.path(),
            json!({
                "app_id": "cli_test_app",
                "verification_token": "verify-token-1",
                "encrypt_key": "route-encrypt-key",
            }),
        );
        let state = make_state(dir.path());

        let err = receive(
            &state,
            HeaderMap::new(),
            text_event("om_plain_downgrade", "verify-token-1"),
        )
        .await
        .expect_err("plaintext payload must be rejected when encrypt key is stored");
        assert!(
            (400..500).contains(&err.status.as_u16()),
            "expected 4xx, got {}",
            err.status.as_u16()
        );
        let msgs = state
            .channels
            .poll_updates("feishu", None, None)
            .await
            .expect("poll");
        assert!(msgs.is_empty(), "downgraded payload must not be queued");

        // A plaintext URL-verification challenge is downgrade traffic
        // too: it must not be answered while encryption is configured.
        let challenge = r#"{"challenge":"abc-123","token":"verify-token-1","type":"url_verification"}"#;
        let err = receive(&state, HeaderMap::new(), challenge.to_string())
            .await
            .expect_err("plaintext challenge must be rejected when encrypt key is stored");
        assert!(
            (400..500).contains(&err.status.as_u16()),
            "expected 4xx, got {}",
            err.status.as_u16()
        );
    }
}
