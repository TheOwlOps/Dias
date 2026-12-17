//! BBP P6 — unified login UI backend (additive only, Amendment A).
//!
//! Three endpoints let the desktop render ONE login UI for every
//! channel from data instead of per-channel bespoke components:
//!
//! - `GET /api/channels/login-flows` — every channel manifest's
//!   login flows, with the compact manifest step strings
//!   (`"user_input:token"`, `"display_and_wait:qr_png"`, …) expanded
//!   into typed step objects (tagged by `kind`).
//! - `POST /api/channels/{id}/login/submit` — performs one step
//!   through the EXISTING write paths only (the legacy registry's
//!   `connect` / `set_channel_secret` / `set_risk_ack`, and registry
//!   v2 bridge handles). No new storage path is created here.
//! - `GET /api/channels/{id}/login/status` — the channel's live
//!   login state resolved from real sources only (registry info,
//!   bridge `account.status`, the stored FB appstate file).
//!
//! Plus the Facebook phase-B cookie import:
//! `POST /api/channels/facebook-personal/login/cookies` hands the
//! exported cookies JSON to the bridge's OWN `import-cookies` CLI —
//! validation and the appstate write stay in the bridge; the core
//! never parses, validates, or writes the appstate itself.
//!
//! Secret hygiene: token values submitted here go straight into the
//! registry write path and are dropped; they never appear in any
//! response, error detail, or log line from this module.

use std::path::{Path, PathBuf};

use axum::{
    extract::{Path as AxumPath, State},
    Json,
};
use serde_json::{json, Value};

use super::super::{
    channels::{
        adapter::{ChannelAdapter as _, TelegramAdapter},
        discord,
        discord_gateway::DiscordAdapter,
        model::{ActionStatus, ChannelAction, ChannelManifest},
        slack_socket::slack_manifest,
        telegram,
    },
    state::{dias_home_dir, AppState},
    ApiError, JsonBody,
};

/// Channel ids the unified login UI covers, in display order: the
/// in-core token channels first, then the bridge-personal ones.
/// A channel is included in `login-flows` only when its manifest
/// declares at least one login flow (messenger declares none — it
/// has no manifest — so it is honestly absent).
const LOGIN_CHANNEL_IDS: &[&str] = &[
    "telegram",
    "discord",
    "slack",
    "feishu",
    "zalo-personal",
    "whatsapp-personal",
    "facebook-personal",
];

/// The manifest for a channel id, resolved from real sources:
/// registry v2 first (production registers the in-core adapters and
/// the supervisors register adopted bridges there — the handle's
/// manifest is the channel's own declaration), then the canonical
/// builtin constructors for channels with no live handle. The
/// telegram/discord fallback constructs a throwaway adapter purely
/// to read its manifest (the constructors are pure; the adapters'
/// manifest fns are private, and this keeps one source of truth).
fn manifest_for(state: &AppState, id: &str) -> Option<ChannelManifest> {
    if let Some(manifest) = state.channel_adapters.manifest(id) {
        return Some(manifest);
    }
    match id {
        "zalo-personal" => Some(ChannelManifest::builtin_zalo_personal()),
        "whatsapp-personal" => Some(ChannelManifest::builtin_whatsapp_personal()),
        "facebook-personal" => Some(ChannelManifest::builtin_facebook_personal()),
        "feishu" => Some(super::super::channels::feishu::feishu_manifest()),
        "slack" => Some(slack_manifest()),
        "telegram" => Some(
            TelegramAdapter::new(dias_home_dir(), telegram::API_BASE.to_string())
                .manifest()
                .clone(),
        ),
        "discord" => Some(
            DiscordAdapter::new(dias_home_dir(), discord::API_BASE.to_string())
                .manifest()
                .clone(),
        ),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Step translation (manifest compact strings → typed step objects)
// ---------------------------------------------------------------------------

/// The pinned risk-ack step prepended to every whatsapp-personal
/// flow: the ack gates the bridge (P2), so the unified UI must
/// collect it before any other step of either flow.
fn risk_ack_step() -> Value {
    json!({
        "kind": "risk_ack",
        "label_i18n": "whatsappPersonal.riskTitle",
        "help_i18n": "whatsappPersonal.riskWarning",
        "checkbox_i18n": "whatsappPersonal.riskCheckbox",
    })
}

/// `(input, label_i18n, help_i18n)` for a `user_input:<field>` step.
fn user_input_field(field: &str) -> (&'static str, String, String) {
    match field {
        "token" => (
            "secret",
            "loginFlow.field.tokenLabel".to_string(),
            "loginFlow.field.tokenHelp".to_string(),
        ),
        "bot_token" => (
            "secret",
            "loginFlow.field.botTokenLabel".to_string(),
            "loginFlow.field.botTokenHelp".to_string(),
        ),
        "app_token" => (
            "secret",
            "loginFlow.field.appTokenLabel".to_string(),
            "loginFlow.field.appTokenHelp".to_string(),
        ),
        // Feishu fields (the credential pair + the webhook secrets).
        "app_id" => (
            "text",
            "loginFlow.field.appIdLabel".to_string(),
            "loginFlow.field.appIdHelp".to_string(),
        ),
        "app_secret" => (
            "secret",
            "loginFlow.field.appSecretLabel".to_string(),
            "loginFlow.field.appSecretHelp".to_string(),
        ),
        "verification_token" => (
            "secret",
            "loginFlow.field.verificationTokenLabel".to_string(),
            "loginFlow.field.verificationTokenHelp".to_string(),
        ),
        "encrypt_key" => (
            "secret",
            "loginFlow.field.encryptKeyLabel".to_string(),
            "loginFlow.field.encryptKeyHelp".to_string(),
        ),
        "phone" => (
            "text",
            "loginFlow.field.phoneLabel".to_string(),
            "loginFlow.field.phoneHelp".to_string(),
        ),
        other => (
            "text",
            format!("loginFlow.field.{other}Label"),
            format!("loginFlow.field.{other}Help"),
        ),
    }
}

/// The pinned instruction content for an
/// `external_instructions:<topic>` step: i18n step keys plus the
/// external links the UI renders. Slack's keys name the five setup
/// steps in the slack_socket module docs (create the app, enable
/// Socket Mode, generate the app token WITH `connections:write`,
/// install, paste both tokens); Discord's name the intent steps;
/// Facebook's reuse the EXISTING `facebookPersonal.loginStep*` keys
/// the bespoke panel already ships.
fn external_instructions_step(topic: &str) -> Value {
    let (steps, links): (Vec<String>, Vec<Value>) = match topic {
        "create-app" => (
            (1..=5)
                .map(|n| format!("loginFlow.instructions.slack.createApp.s{n}"))
                .collect(),
            vec![json!({
                "label_i18n": "loginFlow.instructions.slack.createApp.link1",
                "url": "https://api.slack.com/apps",
            })],
        ),
        "message-content-intent" => (
            (1..=3)
                .map(|n| format!("loginFlow.instructions.discord.messageContentIntent.s{n}"))
                .collect(),
            vec![json!({
                "label_i18n": "loginFlow.instructions.discord.messageContentIntent.link1",
                "url": "https://discord.com/developers/applications",
            })],
        ),
        "import_cookies" => (
            vec![
                "facebookPersonal.loginStep1".to_string(),
                "facebookPersonal.loginStep2".to_string(),
                "facebookPersonal.loginStep3".to_string(),
            ],
            Vec::new(),
        ),
        "feishu-create-app" => (
            (1..=6)
                .map(|n| format!("loginFlow.instructions.feishu.createApp.s{n}"))
                .collect(),
            vec![json!({
                "label_i18n": "loginFlow.instructions.feishu.createApp.link1",
                "url": "https://open.feishu.cn",
            })],
        ),
        other => (vec![format!("loginFlow.instructions.{other}")], Vec::new()),
    };
    json!({
        "kind": "external_instructions",
        "topic": topic,
        "steps_i18n": steps,
        "links": links,
    })
}

/// The typed `cookies_import` step (FB phase-B). `server_action` is
/// computed per request: `bridge_import` when this install can
/// locate the bridge's import-cookies CLI (the same helper the
/// cookies endpoint uses), else `unavailable` with the reason key.
fn cookies_import_step(import_available: bool) -> Value {
    let mut step = json!({
        "kind": "cookies_import",
        "hint_i18n": "loginFlow.cookiesHint",
        "required_cookies": ["c_user", "xs"],
        "server_action": if import_available { "bridge_import" } else { "unavailable" },
    });
    if !import_available {
        step["unavailable_reason_i18n"] = json!("loginFlow.cookiesUnavailable");
    }
    step
}

/// Expand one manifest step string into its typed step object.
fn translate_step(raw: &str, fb_import_available: bool) -> Value {
    let (kind, arg) = match raw.split_once(':') {
        Some((k, a)) => (k, a),
        None => (raw, ""),
    };
    match kind {
        "user_input" => {
            let (input, label, help) = user_input_field(arg);
            json!({
                "kind": "user_input",
                "field": arg,
                "input": input,
                "label_i18n": label,
                "help_i18n": help,
                // Feishu's encrypt_key is the one optional input in
                // the flow model: encryption is opt-in on the app,
                // so the step must be skippable (the renderer honors
                // `required: false` by allowing an empty submit, and
                // `login_submit` treats it as an explicit skip).
                "required": arg != "encrypt_key",
            })
        }
        "external_instructions" => external_instructions_step(arg),
        "display_and_wait" => {
            let display = match arg {
                "qr_png" => "qr_png",
                "code" => "code",
                "invite" => "invite_url",
                "verify-and-socket" => "socket_status",
                other => other,
            };
            json!({
                "kind": "display_and_wait",
                "display": display,
                "poll_interval_ms": 2000,
            })
        }
        "verify" => json!({ "kind": "verify" }),
        // The P6 manifest step of the FB phase-B flow (see
        // `builtin_facebook_personal`).
        "cookies_import" => cookies_import_step(fb_import_available),
        // Tolerate unknown step strings (§3.1 rule 2 spirit): pass
        // them through tagged so the UI can ignore them.
        other => json!({ "kind": "unknown", "raw": other }),
    }
}

/// One channel's `login-flows` entry from its manifest.
fn login_flow_channel_json(manifest: &ChannelManifest, fb_import_available: bool) -> Value {
    let flows: Vec<Value> = manifest
        .login_flows
        .iter()
        .map(|flow| {
            let mut steps: Vec<Value> = flow
                .steps
                .iter()
                .map(|s| translate_step(s, fb_import_available))
                .collect();
            if manifest.id == "whatsapp-personal" {
                steps.insert(0, risk_ack_step());
            }
            json!({
                "id": flow.id,
                "label_i18n": flow.label_i18n,
                "steps": steps,
            })
        })
        .collect();
    json!({
        "id": manifest.id,
        "display_name": manifest.display_name,
        "unofficial": manifest.unofficial,
        "flows": flows,
    })
}

/// `GET /api/channels/login-flows` →
/// `{"channels": [{"id", "display_name", "unofficial", "flows":
/// [{"id", "label_i18n", "steps": [Step]}]}]}`.
///
/// Includes every channel whose manifest declares ≥1 login flow:
/// telegram, discord, slack, feishu, zalo-personal,
/// whatsapp-personal, facebook-personal. Messenger declares no login
/// flow (its connect is the bespoke OAuth/token path) and is absent.
pub async fn login_flows(State(state): State<AppState>) -> Json<Value> {
    let fb_import_available = fb_import_invocation().is_some();
    let channels: Vec<Value> = LOGIN_CHANNEL_IDS
        .iter()
        .filter_map(|id| manifest_for(&state, id))
        .filter(|manifest| !manifest.login_flows.is_empty())
        .map(|manifest| login_flow_channel_json(&manifest, fb_import_available))
        .collect();
    Json(json!({ "channels": channels }))
}

// ---------------------------------------------------------------------------
// POST /api/channels/{id}/login/submit
// ---------------------------------------------------------------------------

/// The submit response shape: `{"ok", "state", "detail"}` with
/// `state` one of `stored` | `connected` | `error` |
/// `bridge_offline` | `unsupported`. Step outcomes are reported in
/// this shape (HTTP 200); only a malformed body fails earlier, at
/// the shared `JsonBody` gate.
fn submit_result(ok: bool, state: &str, detail: Option<String>) -> Json<Value> {
    Json(json!({ "ok": ok, "state": state, "detail": detail }))
}

/// `POST /api/channels/{id}/login/submit` — body
/// `{"flow_id", "step_kind", "field"?, "values": {...}}`.
///
/// Performs ONE step through the existing write paths only:
/// - `user_input` on telegram/discord and slack's `bot_token` →
///   the legacy registry `connect` (live verification + persist —
///   exactly what `connect_channel` calls; the optional slack
///   `app_token` connect-body field is a route-level extra, the
///   registry-level app-token write is `set_channel_secret` below);
/// - slack `app_token` → `set_channel_secret("slack", "app_token")`
///   (honest error when no stored config exists yet — the flow
///   order guarantees `bot_token` was submitted first);
/// - feishu (the renderer submits ONE field per request — see
///   `LoginFlowRenderer`, `values: { [step.field]: value }` — so a
///   two-field credential cannot arrive in a single submit):
///   `app_id` is STAGED as a stored secret via `feishu_stage_app_id`
///   (partial state only — no token, never reported connected);
///   `app_secret` then verifies + persists the pair via
///   `connect_feishu`, taking the app_id from the same payload when
///   present, else from the staged secret (honest error when
///   neither exists); `verification_token` / `encrypt_key` →
///   `set_channel_secret` on the now-existing config (honest error
///   before connect, like slack's `app_token`); an empty
///   `encrypt_key` submit is the flow's explicit skip;
/// - whatsapp-personal `phone` (pairing flow) → the bridge's BBP
///   surface declares NO pairing action (its `account.login.start`
///   starts QR login and takes no phone; pairing exists only on
///   the bridge's legacy `POST /login/pairing` route, which the
///   core cannot reach through the registry-v2 handle — the handle
///   exposes no base URL). With no handle the answer is
///   `bridge_offline`; with a handle it is `unsupported`. Never a
///   fake success;
/// - `risk_ack` with `values.acknowledged == true` →
///   `set_risk_ack` (the same registry call the risk-ack route
///   makes);
/// - `cookies_import` (facebook-personal) → the same import the
///   dedicated cookies endpoint runs.
pub async fn login_submit(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    JsonBody(body): JsonBody,
) -> Json<Value> {
    let step_kind = body
        .get("step_kind")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let values = body.get("values").cloned().unwrap_or_else(|| json!({}));

    match step_kind.as_str() {
        "risk_ack" => {
            let acknowledged = values
                .get("acknowledged")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if !acknowledged {
                return submit_result(
                    false,
                    "error",
                    Some("risk acknowledgement was not confirmed".to_string()),
                );
            }
            match state.channels.set_risk_ack(&id, true) {
                Ok(_) => submit_result(true, "stored", None),
                Err(e) => submit_result(false, "error", Some(e.message)),
            }
        }
        "user_input" => {
            let field = match body.get("field").and_then(Value::as_str) {
                Some(f) if !f.is_empty() => f.to_string(),
                _ => {
                    return submit_result(
                        false,
                        "error",
                        Some("field is required for a user_input step".to_string()),
                    )
                }
            };
            // Feishu's encrypt_key step is optional: an empty submit
            // is the explicit skip (nothing stored, nothing cleared).
            if id == "feishu" && field == "encrypt_key" {
                let blank = values
                    .get("encrypt_key")
                    .and_then(Value::as_str)
                    .map(|v| v.trim().is_empty())
                    .unwrap_or(true);
                if blank {
                    return submit_result(
                        true,
                        "stored",
                        Some("encrypt key skipped — webhook events stay unencrypted".to_string()),
                    );
                }
            }
            let value = match values.get(&field).and_then(Value::as_str) {
                Some(v) if !v.trim().is_empty() => v.trim().to_string(),
                _ => {
                    return submit_result(
                        false,
                        "error",
                        Some(format!("values.{field} is required")),
                    )
                }
            };
            match (id.as_str(), field.as_str()) {
                ("telegram" | "discord", _) | ("slack", "bot_token") => {
                    // The registry `connect` verifies the credential
                    // live before persisting — identical to the
                    // legacy connect route. The cleartext is dropped
                    // as soon as the call returns, and the registry
                    // never echoes it.
                    let result = state.channels.connect(&id, &value).await;
                    drop(value);
                    match result {
                        Ok(info) => submit_result(true, "connected", Some(info.message)),
                        Err(e) => submit_result(false, "error", Some(e.message)),
                    }
                }
                ("slack", "app_token") => {
                    let result = state
                        .channels
                        .set_channel_secret("slack", "app_token", &value);
                    drop(value);
                    match result {
                        Ok(()) => submit_result(true, "stored", None),
                        Err(e) => submit_result(false, "error", Some(e.message)),
                    }
                }
                ("feishu", "app_id") => {
                    // Stage only: the pair is verified when the
                    // app_secret step lands. Staging never connects.
                    let result = state.channels.feishu_stage_app_id(&value);
                    drop(value);
                    match result {
                        Ok(()) => submit_result(true, "stored", None),
                        Err(e) => submit_result(false, "error", Some(e.message)),
                    }
                }
                ("feishu", "app_secret") => {
                    // The credential pair: app_id from this payload
                    // when the caller sent both fields at once, else
                    // the staged secret from the app_id step.
                    let app_id = values
                        .get("app_id")
                        .and_then(Value::as_str)
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .or_else(|| state.channels.channel_secret("feishu", "app_id"));
                    let Some(app_id) = app_id else {
                        drop(value);
                        return submit_result(
                            false,
                            "error",
                            Some(
                                "Feishu App ID is missing — submit the app_id step first (or include values.app_id)"
                                    .to_string(),
                            ),
                        );
                    };
                    let result = state
                        .channels
                        .connect_feishu(&app_id, &value, None, None)
                        .await;
                    drop(value);
                    match result {
                        Ok(info) => submit_result(true, "connected", Some(info.message)),
                        Err(e) => submit_result(false, "error", Some(e.message)),
                    }
                }
                ("feishu", "verification_token") => {
                    let result = state.channels.set_channel_secret(
                        "feishu",
                        "verification_token",
                        &value,
                    );
                    drop(value);
                    match result {
                        Ok(()) => submit_result(true, "stored", None),
                        Err(e) => submit_result(false, "error", Some(e.message)),
                    }
                }
                ("feishu", "encrypt_key") => {
                    let result =
                        state
                            .channels
                            .set_channel_secret("feishu", "encrypt_key", &value);
                    drop(value);
                    match result {
                        Ok(()) => submit_result(true, "stored", None),
                        Err(e) => submit_result(false, "error", Some(e.message)),
                    }
                }
                ("whatsapp-personal", "phone") => {
                    drop(value);
                    if state
                        .channel_adapters
                        .adapter("whatsapp-personal")
                        .is_none()
                    {
                        submit_result(
                            false,
                            "bridge_offline",
                            Some(
                                "WhatsApp Personal bridge is not running — it starts \
                                 after the risk acknowledgement"
                                    .to_string(),
                            ),
                        )
                    } else {
                        submit_result(
                            false,
                            "unsupported",
                            Some(
                                "the WhatsApp bridge's BBP surface has no pairing-code \
                                 action (account.login.start starts QR login and takes \
                                 no phone number); pairing exists only on the bridge's \
                                 legacy /login/pairing route, which the core cannot \
                                 reach through the registry handle"
                                    .to_string(),
                            ),
                        )
                    }
                }
                _ => {
                    drop(value);
                    submit_result(
                        false,
                        "unsupported",
                        Some(format!(
                            "channel '{id}' has no submittable user_input field '{field}'"
                        )),
                    )
                }
            }
        }
        "cookies_import" if id == "facebook-personal" => {
            let cookies_json = values
                .get("cookies_json")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if cookies_json.trim().is_empty() {
                return submit_result(
                    false,
                    "error",
                    Some("values.cookies_json is required".to_string()),
                );
            }
            let verdict = run_fb_cookies_import(&dias_home_dir(), &cookies_json).await;
            let imported = verdict["state"].as_str() == Some("imported");
            submit_result(
                imported,
                if imported { "stored" } else { "error" },
                verdict["detail"].as_str().map(str::to_string),
            )
        }
        other => submit_result(
            false,
            "unsupported",
            Some(format!(
                "step_kind '{other}' is not submittable for channel '{id}'"
            )),
        ),
    }
}

// ---------------------------------------------------------------------------
// GET /api/channels/{id}/login/status
// ---------------------------------------------------------------------------

/// Whether a stored FB session exists at
/// `$DIAS_HOME/facebook_personal/appstate.json` — the exact check
/// `routes::mcp::facebook_personal_payload` makes.
fn fb_appstate_exists(dias_home: &Path) -> bool {
    dias_home
        .join("facebook_personal")
        .join("appstate.json")
        .is_file()
}

/// Whether the channel has any stored config or binding (the same
/// derivation the channel rows use).
fn has_stored_config(state: &AppState, id: &str) -> bool {
    let binding = state.channels.binding(id);
    let risk = state.channels.risk_ack(id);
    binding.bot_id.is_some()
        || binding.auto_reply
        || risk.acknowledged_at.is_some()
        || super::super::channels::stored_channel_file_exists_from(&dias_home_dir(), id)
}

fn login_status_json(
    state: &str,
    risk_acknowledged: bool,
    display: Value,
    detail: Option<String>,
) -> Json<Value> {
    Json(json!({
        "state": state,
        "risk_acknowledged": risk_acknowledged,
        "display": display,
        "detail": detail,
    }))
}

/// `GET /api/channels/{id}/login/status` →
/// `{"state": "connected"|"waiting"|"not_configured"|"error",
///   "risk_acknowledged": bool,
///   "display": null | {"kind": "qr_png", "asset_url"} |
///              {"kind": "qr_text", "value"} |
///              {"kind": "invite_url", "value"},
///   "detail": string|null}`.
///
/// Resolved from real sources only:
/// - telegram/discord/slack: the legacy registry's `info` status
///   (`connected` → connected, `not-configured` → not_configured,
///   anything else → waiting). Discord's invite URL is NEVER
///   emitted: the bot's application id is not stored anywhere the
///   core can read (the gateway adapter caches only the bot's user
///   id after Ready, in-memory), so `display` stays null and the
///   detail says the invite must be built from the application id
///   in the developer portal.
/// - zalo-personal/whatsapp-personal: the registry-v2 handle's
///   `account.status` action, mapped from its `login_state`. The
///   bridges' BBP `account.status` payloads carry NO QR data
///   (verified in `channels/zalo-node/src/bbp.ts` and
///   `channels/whatsapp-node/src/bbp.ts`: `{login_state, account}`,
///   WhatsApp adds `risk_acknowledged`) — so no QR is passed
///   through. A QR proxy route is deliberately NOT added: the
///   registry handle exposes no base URL to relay the bridge's
///   legacy `/qr` route through, so `display` is null.
/// - facebook-personal: a registered handle → connected (bridge
///   adoption already gates on hello `login_state == Connected`);
///   else a stored appstate → waiting; else not_configured.
pub async fn login_status(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Json<Value> {
    let risk_acknowledged = state.channels.risk_ack(&id).acknowledged;
    match id.as_str() {
        "telegram" | "discord" | "slack" | "feishu" => {
            let info = state.channels.info(&id);
            let mapped = match info.status.as_str() {
                "connected" => "connected",
                "not-configured" => "not_configured",
                _ => "waiting",
            };
            let detail = if id == "discord" {
                let invite_note = "the invite URL must be built from the bot's \
                    application id in the Discord developer portal — the core \
                    does not store the application id, so no invite URL is shown";
                Some(match info.detail {
                    Some(d) => format!("{d} — {invite_note}"),
                    None => invite_note.to_string(),
                })
            } else {
                info.detail
            };
            login_status_json(mapped, risk_acknowledged, Value::Null, detail)
        }
        "zalo-personal" | "whatsapp-personal" => {
            match state.channel_adapters.adapter(&id) {
                Some(handle) => {
                    let resp = handle.act(None, ChannelAction::AccountStatus).await;
                    match resp.status {
                        ActionStatus::Ok => {
                            let login_state = resp
                                .data
                                .get("login_state")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string();
                            let mapped = match login_state.as_str() {
                                "connected" => "connected",
                                "error" => "error",
                                _ => "waiting",
                            };
                            // Defensive passthrough: IF a future
                            // bridge status carries a QR string,
                            // surface it as qr_text. Today's bridges
                            // carry none (see the fn docs), so this
                            // is null in practice.
                            let display = match resp.data.get("qr_text").and_then(Value::as_str) {
                                Some(qr) => json!({ "kind": "qr_text", "value": qr }),
                                None => Value::Null,
                            };
                            login_status_json(
                                mapped,
                                risk_acknowledged,
                                display,
                                Some(format!("bridge login_state: {login_state}")),
                            )
                        }
                        _ => login_status_json(
                            "error",
                            risk_acknowledged,
                            Value::Null,
                            Some(
                                resp.data
                                    .get("message")
                                    .and_then(Value::as_str)
                                    .unwrap_or("bridge account.status failed")
                                    .to_string(),
                            ),
                        ),
                    }
                }
                None => {
                    if has_stored_config(&state, &id) {
                        login_status_json(
                            "waiting",
                            risk_acknowledged,
                            Value::Null,
                            Some("bridge not connected yet".to_string()),
                        )
                    } else {
                        login_status_json(
                            "not_configured",
                            risk_acknowledged,
                            Value::Null,
                            Some("no stored config — complete a login flow first".to_string()),
                        )
                    }
                }
            }
        }
        "facebook-personal" => {
            if state.channel_adapters.adapter(&id).is_some() {
                login_status_json("connected", risk_acknowledged, Value::Null, None)
            } else if fb_appstate_exists(&dias_home_dir()) {
                login_status_json(
                    "waiting",
                    risk_acknowledged,
                    Value::Null,
                    Some(
                        "a Facebook session (appstate) is stored, but the bridge \
                         is not connected yet"
                            .to_string(),
                    ),
                )
            } else {
                login_status_json(
                    "not_configured",
                    risk_acknowledged,
                    Value::Null,
                    Some("no stored Facebook session — import cookies first".to_string()),
                )
            }
        }
        _ => login_status_json(
            "error",
            risk_acknowledged,
            Value::Null,
            Some(format!("unknown channel: {id}")),
        ),
    }
}

// ---------------------------------------------------------------------------
// POST /api/channels/facebook-personal/login/cookies
// ---------------------------------------------------------------------------

/// How this install can invoke the bridge's OWN import-cookies
/// mechanism. Investigation of the bridge (read-only):
/// - `channels/facebook-personal/src/cli/import-cookies.ts` is a
///   standalone CLI: `node import-cookies.js <cookies.json>`,
///   validates by logging in, writes the appstate itself to
///   `$DIAS_HOME/facebook_personal/appstate.json` (0600), prints ONE
///   JSON verdict line on stdout (`{"status":"connected",...}` on
///   success, `{"status":"error","error":...}` otherwise) and exits
///   0 / 1 / 2 / 3 / 5.
/// - The shipped SEA binary CANNOT run it: `scripts/build-sea.mjs`
///   bundles only `dist/server.js` (the MCP/BBP server) and
///   `src/server.ts` dispatches no subcommand — there is no
///   `import-cookies` argv path in the binary.
/// So the only invocation path is the dev layout:
/// `channels/facebook-personal/dist/cli/import-cookies.js` run with
/// node. An install with only the SEA binary reports `unavailable`
/// honestly (the phase-A external-instructions flow still works).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum FbImportInvocation {
    /// Run `node <script> <cookies-file>` (dev layout).
    NodeScript(PathBuf),
}

/// Locate the import-cookies CLI under any of `starts`, walking up
/// to 8 parents per start — the same search
/// `bridges::find_dev_script` performs for bridge programs (repo
/// layout `channels/facebook-personal/...` first, then the manual
/// install layout with the tree beside the start dir).
fn fb_import_invocation_from(starts: &[PathBuf]) -> Option<FbImportInvocation> {
    const REL: &str = "channels/facebook-personal/dist/cli/import-cookies.js";
    const FALLBACK_REL: &str = "facebook-personal/dist/cli/import-cookies.js";
    for start in starts {
        let mut dir = start.clone();
        for _ in 0..8 {
            let candidate = dir.join(REL);
            if candidate.is_file() {
                return Some(FbImportInvocation::NodeScript(candidate));
            }
            if !dir.pop() {
                break;
            }
        }
        let candidate = start.join(FALLBACK_REL);
        if candidate.is_file() {
            return Some(FbImportInvocation::NodeScript(candidate));
        }
    }
    None
}

/// `node` on PATH (mirrors `bridges::find_node`'s probe).
fn node_available() -> bool {
    std::process::Command::new("node")
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// The import invocation for THIS install, or `None` when no CLI
/// entry is locatable (or node is missing). This is the single
/// helper both the login-flows endpoint (`server_action`) and the
/// cookies endpoint consult, so the two always agree.
pub(crate) fn fb_import_invocation() -> Option<FbImportInvocation> {
    let mut starts: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            starts.push(dir.to_path_buf());
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        starts.push(cwd);
    }
    let invocation = fb_import_invocation_from(&starts)?;
    node_available().then_some(invocation)
}

/// Write `contents` owner-only from the first byte (0600 on Unix,
/// mirroring `state::write_owner_only`); elsewhere a plain write
/// plus the best-effort permission restriction.
fn write_owner_only_file(path: &Path, contents: &str) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write as _;
        use std::os::unix::fs::OpenOptionsExt as _;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        f.write_all(contents.as_bytes())?;
        f.sync_all()?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        std::fs::write(path, contents)?;
        super::super::state::restrict_permissions(path)
    }
}

/// Run the bridge's import-cookies CLI over `cookies_json` and map
/// its verdict to `{"ok", "state": "imported"|"rejected"|
/// "unavailable", "detail"}`. The cookies payload is written to a
/// 0600 temp file inside the FB state dir and deleted afterwards;
/// its contents are never logged or returned. Validation and the
/// appstate write happen entirely inside the bridge CLI.
pub(crate) async fn run_fb_cookies_import_with(
    invocation: &FbImportInvocation,
    dias_home: &Path,
    cookies_json: &str,
) -> Value {
    let unavailable =
        |detail: &str| json!({ "ok": false, "state": "unavailable", "detail": detail.to_string() });
    let state_dir = dias_home.join("facebook_personal");
    if let Err(e) = std::fs::create_dir_all(&state_dir) {
        return unavailable(&format!("cannot create the Facebook state dir: {e}"));
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = state_dir.join(format!(
        "cookies-import-{}-{nanos}.json",
        std::process::id()
    ));
    if let Err(e) = write_owner_only_file(&tmp, cookies_json) {
        // A partial write may have left cookie material behind:
        // remove the temp file on this path too (reviewer note —
        // every other exit path deletes it below).
        let _ = std::fs::remove_file(&tmp);
        return unavailable(&format!("cannot write the cookies temp file: {e}"));
    }

    let FbImportInvocation::NodeScript(script) = invocation;
    let output = tokio::time::timeout(
        std::time::Duration::from_secs(90),
        tokio::process::Command::new("node")
            .arg(script)
            .arg(&tmp)
            .env("DIAS_HOME", dias_home)
            .kill_on_drop(true)
            .output(),
    )
    .await;
    // The temp file holds the owner's session cookies: delete it on
    // every path (success, rejection, spawn failure, timeout).
    let _ = std::fs::remove_file(&tmp);

    let output = match output {
        Ok(Ok(out)) => out,
        Ok(Err(e)) => {
            return unavailable(&format!("cannot run the import-cookies CLI: {e}"));
        }
        Err(_) => {
            return json!({
                "ok": false,
                "state": "rejected",
                "detail": "cookie import timed out",
            });
        }
    };

    // The CLI prints exactly one JSON verdict line on stdout (its
    // library logging goes to stderr); take the last parseable one.
    let stdout = String::from_utf8_lossy(&output.stdout);
    let verdict = stdout
        .lines()
        .rev()
        .filter(|l| !l.trim().is_empty())
        .find_map(|l| serde_json::from_str::<Value>(l).ok());
    match verdict {
        Some(v) if v.get("status").and_then(Value::as_str) == Some("connected") => {
            json!({ "ok": true, "state": "imported", "detail": Value::Null })
        }
        Some(v) => {
            let detail = v
                .get("error")
                .and_then(Value::as_str)
                .map(|s| s.chars().take(300).collect::<String>())
                .unwrap_or_else(|| "session rejected by the bridge".to_string());
            json!({ "ok": false, "state": "rejected", "detail": detail })
        }
        None => json!({
            "ok": false,
            "state": "rejected",
            "detail": "the import-cookies CLI produced no verdict",
        }),
    }
}

/// The cookies import against this install's located CLI (or the
/// honest `unavailable` verdict when there is none).
async fn run_fb_cookies_import(dias_home: &Path, cookies_json: &str) -> Value {
    match fb_import_invocation() {
        Some(invocation) => run_fb_cookies_import_with(&invocation, dias_home, cookies_json).await,
        None => json!({
            "ok": false,
            "state": "unavailable",
            "detail": "no import-cookies CLI is available in this install \
                       (the bundled bridge binary cannot import cookies; \
                       use the external-instructions login flow)",
        }),
    }
}

/// `POST /api/channels/facebook-personal/login/cookies` — body
/// `{"cookies_json": "<the exported cookies JSON as a string>"}` →
/// `{"ok", "state": "imported"|"rejected"|"unavailable", "detail"}`.
///
/// Hands the payload to the bridge's own import-cookies CLI (see
/// [`FbImportInvocation`]); the core never parses, validates, or
/// writes the appstate itself. `unavailable` is HTTP 200 — it is a
/// state of this install, not a request failure.
pub async fn facebook_cookies_import(
    State(_state): State<AppState>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    let cookies_json = match body.get("cookies_json").and_then(Value::as_str) {
        Some(s) if !s.trim().is_empty() => s.to_string(),
        _ => return Err(ApiError::bad_request("cookies_json is required")),
    };
    Ok(Json(
        run_fb_cookies_import(&dias_home_dir(), &cookies_json).await,
    ))
}

// ---------------------------------------------------------------------------
// Tests (BBP P6)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod login_route_tests {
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

    fn make_state_with_registry(registry: FileChannelRegistry) -> AppState {
        AppState {
            harness: Arc::new(NoHarness),
            tools: Arc::new(EmptyToolRegistry),
            providers: Arc::new(StaticProviderRegistry::default()),
            storage: Arc::new(MemoryStorage::new()),
            updater: Arc::new(GithubUpdater::new("test")),
            channels: Arc::new(registry),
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
            mcp: dias_mcp::McpManager::new(),
            tickets: Arc::new(crate::server::tickets::TicketStore::in_memory()),
        }
    }

    fn make_state(dias_home: &Path) -> AppState {
        make_state_with_registry(FileChannelRegistry::with_base_dir(dias_home.to_path_buf()))
    }

    fn make_state_with_api(dias_home: &Path, api_base: &str) -> AppState {
        make_state_with_registry(FileChannelRegistry::with_base_dir_and_apis(
            dias_home.to_path_buf(),
            api_base.to_string(),
            api_base.to_string(),
            api_base.to_string(),
            api_base.to_string(),
            api_base.to_string(),
            api_base.to_string(),
            api_base.to_string(),
        ))
    }

    fn body(value: Value) -> JsonBody {
        match value {
            Value::Object(map) => JsonBody(map),
            _ => panic!("body must be an object"),
        }
    }

    /// Telegram-format bot token for the mock verify (mirrors the
    /// `GOOD_TOKEN` the channels tests use).
    const GOOD_TOKEN: &str = "123456:TESTTOKEN";

    /// Minimal one-shot mock platform server (the channels tests'
    /// `mock_server` helper is private to that module): accepts one
    /// connection, reads the request, answers the canned JSON body.
    async fn mock_server(status: u16, body: &'static str) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock server");
        let addr = listener.local_addr().expect("mock addr");
        tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.expect("accept");
            let mut req: Vec<u8> = Vec::new();
            let mut buf = vec![0u8; 8192];
            let header_end = loop {
                let n = sock.read(&mut buf).await.expect("read");
                if n == 0 {
                    break None;
                }
                req.extend_from_slice(&buf[..n]);
                if let Some(pos) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                    break Some(pos + 4);
                }
            };
            if let Some(end) = header_end {
                let headers = String::from_utf8_lossy(&req[..end]).into_owned();
                let content_len = headers
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        (k.trim().eq_ignore_ascii_case("content-length"))
                            .then(|| v.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                while req.len() < end + content_len {
                    let n = sock.read(&mut buf).await.expect("read body");
                    if n == 0 {
                        break;
                    }
                    req.extend_from_slice(&buf[..n]);
                }
            }
            let reason = if status == 200 { "OK" } else { "Error" };
            let resp = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            sock.write_all(resp.as_bytes()).await.expect("write");
        });
        format!("http://{addr}")
    }

    fn channel_entry<'a>(flows: &'a Value, id: &str) -> &'a Value {
        flows["channels"]
            .as_array()
            .expect("channels array")
            .iter()
            .find(|c| c["id"] == id)
            .unwrap_or_else(|| panic!("channel {id} missing from login-flows"))
    }

    fn step_kinds(flow: &Value) -> Vec<String> {
        flow["steps"]
            .as_array()
            .expect("steps array")
            .iter()
            .map(|s| s["kind"].as_str().expect("step kind").to_string())
            .collect()
    }

    #[tokio::test]
    async fn login_flows_shape_covers_all_seven_channels() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = make_state(dir.path());
        let resp = login_flows(State(state)).await;
        let v = resp.0;
        let ids: Vec<&str> = v["channels"]
            .as_array()
            .expect("channels array")
            .iter()
            .map(|c| c["id"].as_str().expect("channel id"))
            .collect();
        assert_eq!(
            ids,
            [
                "telegram",
                "discord",
                "slack",
                "feishu",
                "zalo-personal",
                "whatsapp-personal",
                "facebook-personal"
            ]
        );

        // Feishu: [external_instructions, app_id, app_secret,
        // verification_token, encrypt_key] with the pinned setup
        // content; only encrypt_key is optional.
        let fs = channel_entry(&v, "feishu");
        assert_eq!(fs["unofficial"], false);
        let fflow = &fs["flows"][0];
        assert_eq!(fflow["id"], "app");
        assert_eq!(fflow["label_i18n"], "loginFlow.feishuTitle");
        assert_eq!(
            step_kinds(fflow),
            [
                "external_instructions",
                "user_input",
                "user_input",
                "user_input",
                "user_input"
            ]
        );
        assert_eq!(fflow["steps"][0]["topic"], "feishu-create-app");
        assert_eq!(
            fflow["steps"][0]["steps_i18n"],
            json!([
                "loginFlow.instructions.feishu.createApp.s1",
                "loginFlow.instructions.feishu.createApp.s2",
                "loginFlow.instructions.feishu.createApp.s3",
                "loginFlow.instructions.feishu.createApp.s4",
                "loginFlow.instructions.feishu.createApp.s5",
                "loginFlow.instructions.feishu.createApp.s6",
            ])
        );
        assert_eq!(
            fflow["steps"][0]["links"][0]["url"],
            "https://open.feishu.cn"
        );
        let fields: Vec<&str> = fflow["steps"]
            .as_array()
            .expect("steps")
            .iter()
            .filter_map(|s| s["field"].as_str())
            .collect();
        assert_eq!(
            fields,
            ["app_id", "app_secret", "verification_token", "encrypt_key"]
        );
        assert_eq!(fflow["steps"][1]["input"], "text");
        assert_eq!(fflow["steps"][1]["required"], true);
        assert_eq!(fflow["steps"][2]["input"], "secret");
        assert_eq!(fflow["steps"][3]["input"], "secret");
        assert_eq!(fflow["steps"][4]["input"], "secret");
        assert_eq!(fflow["steps"][4]["required"], false);

        // Telegram: a single secret user_input (token).
        let tg = channel_entry(&v, "telegram");
        assert_eq!(tg["unofficial"], false);
        assert_eq!(tg["flows"].as_array().expect("flows").len(), 1);
        assert_eq!(
            tg["flows"][0]["steps"][0],
            json!({
                "kind": "user_input",
                "field": "token",
                "input": "secret",
                "label_i18n": "loginFlow.field.tokenLabel",
                "help_i18n": "loginFlow.field.tokenHelp",
                "required": true,
            })
        );

        // Slack: [external_instructions, user_input, user_input,
        // display_and_wait] with the pinned create-app content.
        let sl = channel_entry(&v, "slack");
        let flow = &sl["flows"][0];
        assert_eq!(
            step_kinds(flow),
            [
                "external_instructions",
                "user_input",
                "user_input",
                "display_and_wait"
            ]
        );
        assert_eq!(flow["steps"][0]["topic"], "create-app");
        assert_eq!(
            flow["steps"][0]["steps_i18n"],
            json!([
                "loginFlow.instructions.slack.createApp.s1",
                "loginFlow.instructions.slack.createApp.s2",
                "loginFlow.instructions.slack.createApp.s3",
                "loginFlow.instructions.slack.createApp.s4",
                "loginFlow.instructions.slack.createApp.s5",
            ])
        );
        assert_eq!(
            flow["steps"][0]["links"][0]["url"],
            "https://api.slack.com/apps"
        );
        assert_eq!(flow["steps"][1]["field"], "bot_token");
        assert_eq!(flow["steps"][1]["input"], "secret");
        assert_eq!(flow["steps"][2]["field"], "app_token");
        assert_eq!(flow["steps"][2]["input"], "secret");
        assert_eq!(flow["steps"][3]["display"], "socket_status");
        assert_eq!(flow["steps"][3]["poll_interval_ms"], 2000);

        // Discord: intent instructions, token, invite display.
        let dc = channel_entry(&v, "discord");
        assert_eq!(
            step_kinds(&dc["flows"][0]),
            ["external_instructions", "user_input", "display_and_wait"]
        );
        assert_eq!(
            dc["flows"][0]["steps"][0]["topic"],
            "message-content-intent"
        );
        assert_eq!(
            dc["flows"][0]["steps"][0]["links"][0]["url"],
            "https://discord.com/developers/applications"
        );
        assert_eq!(dc["flows"][0]["steps"][2]["display"], "invite_url");

        // Zalo: QR display step.
        let zl = channel_entry(&v, "zalo-personal");
        assert_eq!(zl["unofficial"], true);
        assert_eq!(zl["flows"][0]["steps"][0]["kind"], "display_and_wait");
        assert_eq!(zl["flows"][0]["steps"][0]["display"], "qr_png");

        // WhatsApp: BOTH flows start with the pinned risk_ack step.
        let wa = channel_entry(&v, "whatsapp-personal");
        assert_eq!(wa["unofficial"], true);
        let wa_flows = wa["flows"].as_array().expect("wa flows");
        assert_eq!(wa_flows.len(), 2);
        for flow in wa_flows {
            assert_eq!(flow["steps"][0]["kind"], "risk_ack");
            assert_eq!(flow["steps"][0]["label_i18n"], "whatsappPersonal.riskTitle");
            assert_eq!(
                flow["steps"][0]["help_i18n"],
                "whatsappPersonal.riskWarning"
            );
            assert_eq!(
                flow["steps"][0]["checkbox_i18n"],
                "whatsappPersonal.riskCheckbox"
            );
        }
        let pairing = wa_flows
            .iter()
            .find(|f| f["id"] == "pairing")
            .expect("pairing flow");
        assert_eq!(pairing["steps"][1]["field"], "phone");
        assert_eq!(pairing["steps"][1]["input"], "text");
        assert_eq!(pairing["steps"][2]["display"], "code");

        // Facebook: phase-A flow reuses the existing loginStep keys;
        // phase-B is the cookies_import flow.
        let fb = channel_entry(&v, "facebook-personal");
        assert_eq!(fb["unofficial"], true);
        let fb_flows = fb["flows"].as_array().expect("fb flows");
        assert_eq!(fb_flows.len(), 2);
        assert_eq!(
            step_kinds(&fb_flows[0]),
            ["external_instructions", "verify"]
        );
        assert_eq!(
            fb_flows[0]["steps"][0]["steps_i18n"],
            json!([
                "facebookPersonal.loginStep1",
                "facebookPersonal.loginStep2",
                "facebookPersonal.loginStep3",
            ])
        );
        let phase_b = fb_flows
            .iter()
            .find(|f| f["id"] == "cookies_import")
            .expect("cookies_import flow");
        assert_eq!(phase_b["label_i18n"], "loginFlow.cookiesTitle");
        assert_eq!(step_kinds(phase_b), ["cookies_import", "verify"]);
        assert_eq!(phase_b["steps"][0]["hint_i18n"], "loginFlow.cookiesHint");
        assert_eq!(
            phase_b["steps"][0]["required_cookies"],
            json!(["c_user", "xs"])
        );
        // server_action must agree with the shared locator helper.
        let expected = if fb_import_invocation().is_some() {
            "bridge_import"
        } else {
            "unavailable"
        };
        assert_eq!(phase_b["steps"][0]["server_action"], expected);
        if expected == "unavailable" {
            assert_eq!(
                phase_b["steps"][0]["unavailable_reason_i18n"],
                "loginFlow.cookiesUnavailable"
            );
        }
    }

    #[tokio::test]
    async fn submit_telegram_token_connects_through_the_real_registry() {
        let base = mock_server(
            200,
            r#"{"ok":true,"result":{"id":1,"first_name":"T","username":"testbot"}}"#,
        )
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let state = make_state_with_api(dir.path(), &base);

        let resp = login_submit(
            State(state.clone()),
            AxumPath("telegram".to_string()),
            body(json!({
                "flow_id": "token",
                "step_kind": "user_input",
                "field": "token",
                "values": { "token": GOOD_TOKEN },
            })),
        )
        .await;
        assert_eq!(resp.0["ok"], true);
        assert_eq!(resp.0["state"], "connected");
        // The write went through the real registry: the stored file
        // exists and the registry reports the channel connected.
        assert_eq!(state.channels.info("telegram").status, "connected");
        let raw = std::fs::read_to_string(dir.path().join("channels").join("telegram.json"))
            .expect("telegram stored file");
        let stored: Value = serde_json::from_str(&raw).expect("stored JSON");
        assert_eq!(stored["token"], GOOD_TOKEN);
        // The token never appears in the response.
        assert!(!resp.0.to_string().contains(GOOD_TOKEN));
    }

    #[tokio::test]
    async fn submit_slack_app_token_lands_in_secrets_and_never_echoes() {
        let base = mock_server(
            200,
            r#"{"ok":true,"url":"https://t.slack.com/","team":"Dias","user":"diasi","user_id":"U123","bot_id":"B456"}"#,
        )
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let state = make_state_with_api(dir.path(), &base);
        const BOT_TOKEN: &str = "xoxb-test-bot-token";
        const APP_TOKEN: &str = "xapp-test-app-token";

        // app_token BEFORE any stored config: honest error (the
        // flow order guarantees bot_token first).
        let resp = login_submit(
            State(state.clone()),
            AxumPath("slack".to_string()),
            body(json!({
                "flow_id": "token",
                "step_kind": "user_input",
                "field": "app_token",
                "values": { "app_token": APP_TOKEN },
            })),
        )
        .await;
        assert_eq!(resp.0["ok"], false);
        assert_eq!(resp.0["state"], "error");

        // bot_token connects through the registry.
        let resp = login_submit(
            State(state.clone()),
            AxumPath("slack".to_string()),
            body(json!({
                "flow_id": "token",
                "step_kind": "user_input",
                "field": "bot_token",
                "values": { "bot_token": BOT_TOKEN },
            })),
        )
        .await;
        assert_eq!(resp.0["ok"], true);
        assert_eq!(resp.0["state"], "connected");

        // app_token now lands in the stored secrets.
        let resp = login_submit(
            State(state.clone()),
            AxumPath("slack".to_string()),
            body(json!({
                "flow_id": "token",
                "step_kind": "user_input",
                "field": "app_token",
                "values": { "app_token": APP_TOKEN },
            })),
        )
        .await;
        assert_eq!(resp.0["ok"], true);
        assert_eq!(resp.0["state"], "stored");
        let raw = std::fs::read_to_string(dir.path().join("channels").join("slack.json"))
            .expect("slack stored file");
        let stored: Value = serde_json::from_str(&raw).expect("stored JSON");
        assert_eq!(stored["token"], BOT_TOKEN);
        assert_eq!(stored["secrets"]["app_token"], APP_TOKEN);

        // Neither token ever appears in any login endpoint response.
        let flows = login_flows(State(state.clone())).await.0.to_string();
        let status = login_status(State(state.clone()), AxumPath("slack".to_string()))
            .await
            .0
            .to_string();
        let list = super::super::channels::list_channels(State(state.clone()))
            .await
            .0
            .to_string();
        for surface in [&flows, &status, &list] {
            assert!(!surface.contains(APP_TOKEN), "app token leaked: {surface}");
            assert!(!surface.contains(BOT_TOKEN), "bot token leaked: {surface}");
        }
        assert_eq!(
            login_status(State(state), AxumPath("slack".to_string()))
                .await
                .0["state"],
            "connected"
        );
    }

    /// A mock Feishu base serving `count` identical combined
    /// responses (tenant token + bot info in one payload).
    async fn feishu_mock_server_n(
        count: usize,
    ) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock server");
        let addr = listener.local_addr().expect("mock addr");
        tokio::spawn(async move {
            const BODY: &str = r#"{"code":0,"msg":"success","tenant_access_token":"t-mock-token","expire":7200,"bot":{"app_name":"Diasi","open_id":"ou_bot123"},"data":{"message_id":"om_1"}}"#;
            for _ in 0..count {
                let (mut sock, _) = listener.accept().await.expect("accept");
                let mut req: Vec<u8> = Vec::new();
                let mut buf = vec![0u8; 8192];
                let header_end = loop {
                    let n = sock.read(&mut buf).await.expect("read");
                    if n == 0 {
                        break None;
                    }
                    req.extend_from_slice(&buf[..n]);
                    if let Some(pos) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                        break Some(pos + 4);
                    }
                };
                if let Some(end) = header_end {
                    let headers = String::from_utf8_lossy(&req[..end]).into_owned();
                    let content_len = headers
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            (k.trim().eq_ignore_ascii_case("content-length"))
                                .then(|| v.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    while req.len() < end + content_len {
                        let n = sock.read(&mut buf).await.expect("read body");
                        if n == 0 {
                            break;
                        }
                        req.extend_from_slice(&buf[..n]);
                    }
                }
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{BODY}",
                    BODY.len()
                );
                sock.write_all(resp.as_bytes()).await.expect("write");
            }
        });
        format!("http://{addr}")
    }

    fn make_state_feishu(dias_home: &Path, api_base: &str) -> AppState {
        make_state_with_registry(
            FileChannelRegistry::with_base_dir(dias_home.to_path_buf())
                .with_feishu_api(api_base.to_string()),
        )
    }

    #[tokio::test]
    async fn submit_feishu_flow_stages_then_connects_and_stores_secrets() {
        let base = feishu_mock_server_n(2).await;
        let dir = tempfile::tempdir().expect("tempdir");
        let state = make_state_feishu(dir.path(), &base);
        const APP_SECRET: &str = "feishu-test-app-secret";

        let submit = |state: AppState, field: &str, values: Value| {
            login_submit(
                State(state),
                AxumPath("feishu".to_string()),
                body(json!({
                    "flow_id": "app",
                    "step_kind": "user_input",
                    "field": field,
                    "values": values,
                })),
            )
        };

        // app_secret with NO staged app_id and none in the payload:
        // honest error — the pair cannot be verified.
        let resp = submit(
            state.clone(),
            "app_secret",
            json!({ "app_secret": APP_SECRET }),
        )
        .await;
        assert_eq!(resp.0["ok"], false);
        assert_eq!(resp.0["state"], "error");
        assert!(
            resp.0["detail"].as_str().expect("detail").contains("app_id"),
            "detail: {}",
            resp.0
        );

        // verification_token before any config exists: honest error
        // (like slack's app_token before bot_token).
        let resp = submit(
            state.clone(),
            "verification_token",
            json!({ "verification_token": "vt-early" }),
        )
        .await;
        assert_eq!(resp.0["ok"], false);
        assert_eq!(resp.0["state"], "error");

        // app_id stages partial state only — NOT a connection.
        let resp = submit(state.clone(), "app_id", json!({ "app_id": "cli_test_app" })).await;
        assert_eq!(resp.0["ok"], true);
        assert_eq!(resp.0["state"], "stored");
        assert_eq!(state.channels.info("feishu").status, "not-configured");

        // app_secret verifies the pair live (2 mock requests) and
        // persists through connect_feishu.
        let resp = submit(
            state.clone(),
            "app_secret",
            json!({ "app_secret": APP_SECRET }),
        )
        .await;
        assert_eq!(resp.0["ok"], true);
        assert_eq!(resp.0["state"], "connected");
        assert_eq!(state.channels.info("feishu").status, "connected");
        assert!(!resp.0.to_string().contains(APP_SECRET));

        // verification_token + encrypt_key land as stored secrets.
        let resp = submit(
            state.clone(),
            "verification_token",
            json!({ "verification_token": "vt-1" }),
        )
        .await;
        assert_eq!(resp.0["ok"], true);
        assert_eq!(resp.0["state"], "stored");
        let resp = submit(
            state.clone(),
            "encrypt_key",
            json!({ "encrypt_key": "ek-1" }),
        )
        .await;
        assert_eq!(resp.0["ok"], true);
        let raw = std::fs::read_to_string(dir.path().join("channels").join("feishu.json"))
            .expect("feishu stored file");
        let stored: Value = serde_json::from_str(&raw).expect("stored JSON");
        assert_eq!(stored["token"], APP_SECRET);
        assert_eq!(stored["secrets"]["app_id"], "cli_test_app");
        assert_eq!(stored["secrets"]["verification_token"], "vt-1");
        assert_eq!(stored["secrets"]["encrypt_key"], "ek-1");

        // An empty encrypt_key submit elsewhere is an explicit skip.
        let dir2 = tempfile::tempdir().expect("tempdir");
        let state2 = make_state_feishu(dir2.path(), &base);
        let resp = submit(state2, "encrypt_key", json!({ "encrypt_key": "" })).await;
        assert_eq!(resp.0["ok"], true);
        assert_eq!(resp.0["state"], "stored");

        // login/status maps the registry info for feishu.
        let status = login_status(State(state), AxumPath("feishu".to_string())).await;
        assert_eq!(status.0["state"], "connected");
    }

    #[tokio::test]
    async fn submit_risk_ack_flips_login_status_flag() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = make_state(dir.path());

        let before = login_status(
            State(state.clone()),
            AxumPath("whatsapp-personal".to_string()),
        )
        .await;
        assert_eq!(before.0["risk_acknowledged"], false);
        assert_eq!(before.0["state"], "not_configured");

        // Unconfirmed ack is an error, not a silent store.
        let resp = login_submit(
            State(state.clone()),
            AxumPath("whatsapp-personal".to_string()),
            body(json!({
                "flow_id": "qr",
                "step_kind": "risk_ack",
                "values": { "acknowledged": false },
            })),
        )
        .await;
        assert_eq!(resp.0["ok"], false);
        assert!(!state.channels.risk_ack("whatsapp-personal").acknowledged);

        let resp = login_submit(
            State(state.clone()),
            AxumPath("whatsapp-personal".to_string()),
            body(json!({
                "flow_id": "qr",
                "step_kind": "risk_ack",
                "values": { "acknowledged": true },
            })),
        )
        .await;
        assert_eq!(resp.0["ok"], true);
        assert_eq!(resp.0["state"], "stored");

        let after = login_status(
            State(state.clone()),
            AxumPath("whatsapp-personal".to_string()),
        )
        .await;
        assert_eq!(after.0["risk_acknowledged"], true);
        // Stored config exists now (created by the ack write) but
        // no bridge handle → waiting, honestly not connected.
        assert_eq!(after.0["state"], "waiting");
    }

    #[tokio::test]
    async fn submit_whatsapp_phone_is_honest_without_a_bridge() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = make_state(dir.path());
        let resp = login_submit(
            State(state),
            AxumPath("whatsapp-personal".to_string()),
            body(json!({
                "flow_id": "pairing",
                "step_kind": "user_input",
                "field": "phone",
                "values": { "phone": "+84901234567" },
            })),
        )
        .await;
        assert_eq!(resp.0["ok"], false);
        assert_eq!(resp.0["state"], "bridge_offline");
    }

    #[tokio::test]
    async fn login_status_maps_registry_info_for_token_channels() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = make_state(dir.path());
        let tg = login_status(State(state.clone()), AxumPath("telegram".to_string())).await;
        assert_eq!(tg.0["state"], "not_configured");
        assert_eq!(tg.0["display"], Value::Null);
        // Discord: never a fabricated invite URL.
        let dc = login_status(State(state.clone()), AxumPath("discord".to_string())).await;
        assert_eq!(dc.0["state"], "not_configured");
        assert_eq!(dc.0["display"], Value::Null);
        assert!(
            dc.0["detail"]
                .as_str()
                .expect("discord detail")
                .contains("application id"),
            "discord detail must explain the invite: {}",
            dc.0
        );
        // Facebook: no handle, no stored appstate in the test env.
        let fb = login_status(
            State(state.clone()),
            AxumPath("facebook-personal".to_string()),
        )
        .await;
        assert_eq!(fb.0["state"], "not_configured");
        assert_eq!(fb.0["risk_acknowledged"], false);
        // Unknown channel: honest error state.
        let un = login_status(State(state), AxumPath("no-such".to_string())).await;
        assert_eq!(un.0["state"], "error");
    }

    // -- Facebook cookie import ------------------------------------

    /// A fake import-cookies CLI with the real CLI's verdict shape:
    /// it checks the temp file it is handed for the required
    /// cookies (like the real validation's first gate) and prints
    /// the one-line JSON verdict on stdout.
    fn write_fake_cli(dir: &Path) -> PathBuf {
        let script = dir.join("import-cookies.js");
        std::fs::write(
            &script,
            r#"
const fs = require("fs");
const file = process.argv[2];
let cookies;
try { cookies = JSON.parse(fs.readFileSync(file, "utf8")); }
catch (e) { console.log(JSON.stringify({ status: "error", error: "cannot read cookies file" })); process.exit(2); }
const names = new Set(cookies.map((c) => c.name));
for (const required of ["c_user", "xs"]) {
  if (!names.has(required)) {
    console.log(JSON.stringify({ status: "error", error: `cookies file is missing "${required}"` }));
    process.exit(3);
  }
}
console.log(JSON.stringify({ status: "connected", user_id: "1000", appstate: "/unused/appstate.json" }));
process.exit(0);
"#,
        )
        .expect("write fake cli");
        script
    }

    #[tokio::test]
    async fn cookies_import_with_fake_cli_imported_and_rejected() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cli_dir = dir.path().join("cli-home");
        std::fs::create_dir_all(&cli_dir).expect("cli dir");
        let script = write_fake_cli(&cli_dir);
        let invocation = FbImportInvocation::NodeScript(script);
        let dias_home = dir.path().join("dias-home");

        // Imported verdict.
        let ok = run_fb_cookies_import_with(
            &invocation,
            &dias_home,
            r#"[{"name":"c_user","value":"1000"},{"name":"xs","value":"secret-xs"}]"#,
        )
        .await;
        assert_eq!(ok["ok"], true);
        assert_eq!(ok["state"], "imported");
        // The temp cookies file was deleted; no cookies remain.
        let fb_dir = dias_home.join("facebook_personal");
        let leftovers: Vec<_> = std::fs::read_dir(&fb_dir)
            .expect("fb state dir")
            .filter_map(|e| e.ok())
            .collect();
        assert!(
            leftovers.is_empty(),
            "temp file must be deleted: {leftovers:?}"
        );

        // Rejected verdict (missing `xs`, like the real CLI's gate).
        // The input deliberately carries a secret-looking cookie
        // value so the no-echo assertion below is meaningful.
        let bad = run_fb_cookies_import_with(
            &invocation,
            &dias_home,
            r#"[{"name":"c_user","value":"secret-cuser"}]"#,
        )
        .await;
        assert_eq!(bad["ok"], false);
        assert_eq!(bad["state"], "rejected");
        assert!(
            bad["detail"].as_str().expect("detail").contains("xs"),
            "detail: {}",
            bad
        );
        // The verdict/detail never carries a cookie value.
        assert!(!bad.to_string().contains("secret-cuser"));
    }

    #[tokio::test]
    async fn cookies_import_unavailable_without_a_locatable_cli() {
        let dir = tempfile::tempdir().expect("tempdir");
        // No CLI anywhere under the search roots.
        assert_eq!(fb_import_invocation_from(&[dir.path().to_path_buf()]), None);
        // A dev-layout tree IS located.
        let cli = dir
            .path()
            .join("channels/facebook-personal/dist/cli/import-cookies.js");
        std::fs::create_dir_all(cli.parent().expect("cli parent")).expect("mkdir");
        std::fs::write(&cli, "// fake").expect("write cli");
        assert_eq!(
            fb_import_invocation_from(&[dir.path().to_path_buf()]),
            Some(FbImportInvocation::NodeScript(cli))
        );

        // The HTTP handler's unavailable case: this test process's
        // own install has no locatable CLI (no dist tree in the
        // worktree), so the endpoint answers 200 + unavailable.
        if fb_import_invocation().is_none() {
            let dir2 = tempfile::tempdir().expect("tempdir");
            let state = make_state(dir2.path());
            let resp = facebook_cookies_import(State(state), body(json!({ "cookies_json": "[]" })))
                .await
                .expect("unavailable is a 200 state, not an HTTP error");
            assert_eq!(resp.0["ok"], false);
            assert_eq!(resp.0["state"], "unavailable");
        }
    }
}
