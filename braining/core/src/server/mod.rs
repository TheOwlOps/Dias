//! Axum HTTP server: router construction, CORS, and `serve()`.
//!
//! Route inventory:
//!
//! ```text
//! GET    /api/health  /api/version  /api/updates/check  /api/logs
//!        /api/activity  /api/sessions  /api/channels  /api/channels/status
//!        /api/dag/status
//!        /api/tools  /api/skills  /api/groups  /api/bots
//!        /api/bot-groups  /api/bot-groups/{id}
//!        /api/providers  /api/providers/ollama/status
//!        /api/marketplace  /api/marketplace/installed
//! POST   /api/chat  /api/tools/run  /api/groups/mute  /api/groups/policy
//!        /api/bots  /api/bots/active  /api/bots/{id}/message
//!        /api/bot-groups  /api/bot-groups/{id}/bots
//!        /api/bot-groups/{id}/message  /api/providers/config
//!        /api/providers/test  /api/marketplace/install
//!        /api/marketplace/uninstall
//!        /api/channels/{id}/connect  /api/channels/{id}/disconnect
//!        /api/channels/{id}/test  /api/channels/{id}/binding
//! PUT    /api/bots/{id}
//! DELETE /api/bots/{id}  /api/bot-groups/{id}
//!        /api/bot-groups/{id}/bots/{bot_id}
//! ```

pub mod admission;
pub mod attention;
#[cfg(test)]
mod attention_rig_tests;
#[cfg(test)]
mod primary_bot_tests;
pub mod attachments;
pub mod auth;
pub mod approval_followup;
pub mod approvals;
pub mod auto_review;

/// Port for OAuth callbacks (must match the redirect URIs registered).
pub const OAUTH_CALLBACK_PORT: u16 = 18081;
pub mod bridges;
pub mod channel_runner;
pub mod channels;
pub mod cron;
pub mod defaults;
pub mod digests;
pub mod provider_defs;
pub mod file_providers;
pub mod goal_runner;
pub mod initiative;
pub mod long_runs;
pub mod meeting_followup;
pub mod plan_gate;
pub mod park_questions;
pub mod price_watcher;
pub mod proactive;
pub mod landing_page;
pub mod language;
pub mod oauth_state;
pub mod routine_drafts;
pub mod routine_triggers;
pub mod shift_reports;
pub mod super_agent;
pub mod tickets;
pub mod work_contract;
pub mod routes;
pub mod state;
pub mod turn_pool;
pub mod usage;

pub use channels::FileChannelRegistry;
pub use file_providers::FileProviderRegistry;
pub use state::{
    channel_credential_hint, epoch_to_iso, normalize_str_list, now_epoch, now_iso, parse_ts_iso,
    split_marketplace_id, AppState, AutoReplyBinding, Bot, BotGroup, BotGroupMessage, BotTools, BoxFuture, ChannelConnectInfo,
    ChannelError, ChannelInfo, ChannelRegistry, DagNode, Group, GroupMessageMeta, GroupPlanStep,
    Harness, LogEntry,
    MarketplaceError, NewBot, OllamaStatus, PluginMeta, ProviderConfig, ProviderConfigError,
    ProviderMeta, ProviderRegistry, SessionSummary, Storage, StorageError, ToolInfo, ToolRegistry, TurnError,
    TurnRequest, TurnResult, UpdateInfo, Updater,
    ACTIVITY_FRESH_SEC, CHAT_STRATEGIES, KNOWN_CHANNELS, LOG_MAX, MAX_BODY_BYTES,
};

use std::{
    net::SocketAddr,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};

use axum::{
    body::Bytes,
    extract::FromRequest,
    http::{header, request::Parts, HeaderMap, HeaderValue, Method, Request, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
    Json, Router,
};
use serde_json::{Map, Value};
use tower_http::cors::{AllowOrigin, CorsLayer};

// ---------------------------------------------------------------------------
// ApiError: every error answers {"error": "..."} with the right status code.
// ---------------------------------------------------------------------------

/// API error: serializes as `{"error": message}` — the contract shape
/// Python's `_error` / `send_error` produce for every failure. An error
/// carrying a machine-readable `code` (see [`ApiError::with_code`])
/// serializes one extra sibling field, `{"error": ..., "code": ...}`;
/// errors without a code keep the exact legacy shape.
#[derive(Debug)]
pub struct ApiError {
    status: StatusCode,
    message: String,
    code: Option<String>,
    /// Extra sibling fields merged into the error body (e.g. the
    /// CVE verdict on a blocked install). `None` keeps the exact
    /// legacy `{error}` / `{error, code}` shape.
    extra: Option<Value>,
}

impl ApiError {
    pub fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self { status, message: message.into(), code: None, extra: None }
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, message)
    }

    /// Attach a stable machine-readable error code so clients can map
    /// this failure to localized copy instead of showing the raw
    /// message (the v0.4.0 chat incident: the session guard's 400 was
    /// rendered verbatim inside a "backend is not running" banner).
    pub fn with_code(mut self, code: impl Into<String>) -> Self {
        self.code = Some(code.into());
        self
    }

    /// Attach extra sibling fields to the error body (merged over
    /// `{error}`; an `error` key inside `extra` never wins).
    pub fn with_extra(mut self, extra: Value) -> Self {
        self.extra = Some(extra);
        self
    }

    pub fn status(&self) -> StatusCode {
        self.status
    }

    /// The human-readable error message (the `{"error": ...}` body).
    pub fn message(&self) -> &str {
        &self.message
    }

    /// The machine-readable error code, when one was attached.
    pub fn code(&self) -> Option<&str> {
        self.code.as_deref()
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut body = match self.code {
            Some(code) => serde_json::json!({ "error": self.message, "code": code }),
            None => serde_json::json!({ "error": self.message }),
        };
        if let (Some(Value::Object(extra)), Some(obj)) = (self.extra, body.as_object_mut()) {
            for (k, v) in extra {
                if k != "error" {
                    obj.insert(k, v);
                }
            }
        }
        (self.status, Json(body)).into_response()
    }
}

// ---------------------------------------------------------------------------
// JsonBody: strict JSON-object extractor with the Python error shapes.
// ---------------------------------------------------------------------------

/// Extracts the request body as a JSON object, enforcing Python's
/// `_read_json_body` contract:
/// - body > 1 MiB → 400 `"request body too large"`
/// - empty/whitespace body → `{}`
/// - invalid JSON → 400 `"request body is not valid JSON"`
/// - valid JSON that is not an object → 400 `"request body must be a JSON object"`
///
/// plus a Content-Type gate (CSRF hardening): a present `Content-Type` must
/// start with `application/json` (parameters like `; charset=utf-8` are
/// allowed), and a non-empty body without any `Content-Type` is rejected —
/// both answer `415`. Rationale: a hostile page's `fetch(mode: "no-cors")`
/// cannot set `Content-Type: application/json` (the browser downgrades it to
/// `text/plain`, a CORS-safelisted value), so this closes the simple-request
/// hole for every JSON endpoint, including the auth-exempt webhooks.
pub struct JsonBody(pub Map<String, Value>);

/// Rejection used when the Content-Type gate trips.
fn unsupported_media_type() -> ApiError {
    ApiError::new(
        StatusCode::UNSUPPORTED_MEDIA_TYPE,
        "unsupported media type: Content-Type must be application/json",
    )
}

/// Parse raw request bytes as a JSON object, enforcing the [`JsonBody`]
/// contract (size cap, empty → `{}`, invalid JSON → 400, non-object → 400).
/// Split out so routes that need the raw bytes first (webhook HMAC
/// verification must run on the exact bytes the platform signed) share the
/// identical parsing rules.
pub(crate) fn parse_json_object_body(bytes: &[u8]) -> Result<Map<String, Value>, ApiError> {
    if bytes.len() > MAX_BODY_BYTES {
        return Err(ApiError::bad_request("request body too large"));
    }
    if bytes.iter().all(|b| b.is_ascii_whitespace()) {
        return Ok(Map::new());
    }
    let value: Value = serde_json::from_slice(bytes)
        .map_err(|_| ApiError::bad_request("request body is not valid JSON"))?;
    match value {
        Value::Object(map) => Ok(map),
        _ => Err(ApiError::bad_request("request body must be a JSON object")),
    }
}

/// The [`JsonBody`] Content-Type gate (CSRF hardening) as a standalone step:
/// a present `Content-Type` must start with `application/json`, and a
/// non-empty body without any `Content-Type` is rejected — both answer 415.
/// Routes that must see the raw bytes before parsing (webhook signature
/// verification) call this to enforce the identical contract.
pub(crate) fn check_json_content_type(
    headers: &HeaderMap,
    bytes: &[u8],
) -> Result<(), ApiError> {
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.to_ascii_lowercase());
    let body_empty = bytes.iter().all(|b| b.is_ascii_whitespace());
    match content_type.as_deref() {
        Some(ct) if !ct.trim_start().starts_with("application/json") => {
            Err(unsupported_media_type())
        }
        // A body that claims no type is not JSON we can trust.
        None if !body_empty => Err(unsupported_media_type()),
        _ => Ok(()),
    }
}

impl<S> FromRequest<S> for JsonBody
where
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request(req: Request<axum::body::Body>, _state: &S) -> Result<Self, Self::Rejection> {
        let headers = req.headers().clone();
        let bytes = Bytes::from_request(req, _state)
            .await
            .map_err(|_| ApiError::bad_request("failed to read request body"))?;
        check_json_content_type(&headers, &bytes)?;
        parse_json_object_body(&bytes).map(JsonBody)
    }
}

// ---------------------------------------------------------------------------
// CORS: the Dias desktop shell + local dev servers only.
//
// Previously this predicate also accepted ANY `https://` / `http://` origin,
// which let every website on the internet call the loopback API from the
// user's browser. Origins are now matched strictly by [`auth::is_trusted_origin`]
// (bare-host comparison — `https://tauri.localhost.evil.com` does NOT match).
// ---------------------------------------------------------------------------

fn cors_layer() -> CorsLayer {
    CorsLayer::new()
        .allow_origin(AllowOrigin::predicate(
            |origin: &HeaderValue, _parts: &Parts| auth::is_trusted_origin(origin),
        ))
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
            Method::OPTIONS,
        ])
        // `X-Dias-Token` is the non-standard auth header the API accepts as an
        // alternative to `Authorization: Bearer`; it must be listed or the
        // browser strips it from cross-origin requests during preflight.
        .allow_headers([
            header::CONTENT_TYPE,
            header::ACCEPT,
            header::AUTHORIZATION,
            header::HeaderName::from_static("x-dias-token"),
        ])
        .max_age(Duration::from_secs(600))
}

// ---------------------------------------------------------------------------
// Router
// ---------------------------------------------------------------------------

/// Unknown routes answer 404 `{"error": "not found"}` (Python's else branch).
async fn not_found() -> ApiError {
    ApiError::not_found("not found")
}

/// Build the full v1 router. Exported so tests and embedders can drive it
/// in-process with a mock [`AppState`].
///
/// The per-install API token is loaded (or generated on first run) from
/// `$DIAS_HOME/.api_token` and enforced on every non-exempt `/api/*` route
/// by [`auth::api_auth_middleware`] — the global owner gate: no Origin
/// bypass remains (see [`auth`] for the threat model and the exempt list:
/// health/version probes, browser-driven OAuth callbacks, platform
/// webhook ingress, routine webhooks).
pub fn router(state: AppState) -> Router {
    let token = match auth::load_or_create_api_token() {
        Ok(token) => token,
        Err(e) => {
            // Fail closed: an ephemeral random token nobody knows. The token
            // check still runs (the desktop shell passes via trusted Origin),
            // we just cannot persist the secret this run. A second getrandom
            // failure means the machine has no entropy at all — refuse to
            // start rather than serve with a weak token.
            eprintln!("[dias-core] WARNING: {e}; using an ephemeral API token for this boot only");
            auth::generate_token().expect("getrandom failed twice: no entropy source")
        }
    };
    router_with_token(state, token)
}

/// [`router`] with an explicit API token. Tests use this to drive the full
/// stack (auth middleware included) without touching `$DIAS_HOME`.
pub fn router_with_token(state: AppState, token: String) -> Router {
    use routes::*;

    // Layer order (axum applies `.layer()` inside-out: the LAST call is the
    // outermost): CORS answers preflight OPTIONS before the auth middleware
    // ever sees them, so browser preflights never need the token.
    let auth_layer =
        axum::middleware::from_fn_with_state(Arc::new(token), auth::api_auth_middleware);

    Router::new()
        // health / version
        .route("/api/health", get(health::health))
        .route("/api/version", get(health::version))
        .route("/api/updates/check", get(misc::updates_check))
        // chat
        .route("/api/chat", post(chat::chat))
        .route("/api/turns/cancel", post(bots::cancel_turn))
        .route("/api/turns/status", get(bots::turn_status))
        // tools
        .route("/api/tools", get(tools::list_tools))
        .route("/api/tools/run", post(tools::run_tool))
        // skills
        .route(
            "/api/sidebar/order",
            get(misc::sidebar_order).put(misc::set_sidebar_order),
        )
        .route(
            "/api/sidebar/pins",
            get(misc::sidebar_pins).put(misc::set_sidebar_pins),
        )
        .route("/api/skills", get(misc::list_skills))
        .route("/api/skills/marketplace", get(misc::skill_marketplace))
        .route("/api/skills/install", post(misc::skill_install))
        .route("/api/skills/install-pack", post(misc::skill_install_pack))
        .route(
            "/api/skills/staging/approve-all",
            post(misc::skill_staging_approve_all),
        )
        .route("/api/knowledge", get(misc::knowledge_list))
        .route("/api/knowledge/ingest", post(misc::knowledge_ingest))
        .route("/api/knowledge/{id}", axum::routing::delete(misc::knowledge_delete))
        .route("/api/skills/{name}/readme", get(misc::skill_readme))
        .route("/api/skills/registry", get(misc::skill_registry))
        .route("/api/skills/registry/publish", post(misc::skill_registry_publish))
        .route("/api/skills/registry/rate", post(misc::skill_registry_rate))
        .route("/api/skills/staging", get(misc::skill_staging_list))
        .route(
            "/api/skills/staging/{name}/approve",
            post(misc::skill_staging_approve),
        )
        .route(
            "/api/skills/staging/{name}/reject",
            post(misc::skill_staging_reject),
        )
        // interactive report pages (bot-created HTML artifacts)
        .route("/api/pages", get(misc::list_pages))
        .route("/api/pages/{slug}", get(misc::get_page).delete(misc::delete_page))
        // channels (fully qualified: `channels` also names the sibling
        // `server::channels` module)
        .route("/api/channels", get(routes::channels::list_channels))
        .route(
            "/api/channels/{id}/connect",
            post(routes::channels::connect_channel),
        )
        .route(
            "/api/channels/{id}/disconnect",
            post(routes::channels::disconnect_channel),
        )
        .route(
            "/api/channels/{id}/test",
            post(routes::channels::test_channel),
        )
        .route(
            "/api/channels/{id}/binding",
            post(routes::channels::set_channel_binding),
        )
        .route(
            "/api/channels/{id}/risk-ack",
            post(routes::channels::set_channel_risk_ack),
        )
        // BBP P6 unified login UI backend (additive; see routes::login).
        .route(
            "/api/channels/login-flows",
            get(routes::login::login_flows),
        )
        .route(
            "/api/channels/{id}/login/submit",
            post(routes::login::login_submit),
        )
        .route(
            "/api/channels/{id}/login/status",
            get(routes::login::login_status),
        )
        .route(
            "/api/channels/facebook-personal/login/cookies",
            post(routes::login::facebook_cookies_import),
        )
        .route(
            "/api/channels/facebook-personal/setup",
            post(routes::channels::facebook_personal_setup),
        )
        .route(
            "/api/channels/{id}/updates",
            get(routes::channels::poll_updates),
        )
        // Messenger Facebook OAuth login flow (browser-based, no token paste).
        .route(
            "/api/channels/messenger/oauth/config",
            get(routes::channels::messenger_oauth_config_status)
                .post(routes::channels::save_messenger_oauth_config),
        )
        .route(
            "/api/channels/messenger/oauth/start",
            get(routes::channels::messenger_oauth_start),
        )
        .route(
            "/api/channels/messenger/oauth/callback",
            get(routes::channels::messenger_oauth_callback),
        )
        // Webhook ingress for platforms without a polling API.
        .route(
            "/api/channels/messenger/webhook",
            get(routes::channels::messenger_webhook_verify)
                .post(routes::channels::messenger_webhook_receive),
        )
        .route(
            "/api/channels/whatsapp/webhook",
            get(routes::channels::whatsapp_webhook_verify)
                .post(routes::channels::whatsapp_webhook_receive),
        )
        .route(
            "/api/channels/line/webhook",
            post(routes::channels::line_webhook_receive),
        )
        .route(
            "/api/channels/zalo/webhook",
            post(routes::channels::zalo_webhook_receive),
        )
        .route(
            "/api/channels/feishu/webhook",
            post(routes::channels::feishu_webhook_receive),
        )
        .route(
            "/api/channels/{id}/webhook/verify-token",
            post(routes::channels::set_webhook_verify_token),
        )
        // Generic channel operations: POST /api/channels/{id}/ops/{operation}.
        .route(
            "/api/channels/{id}/ops/{operation}",
            post(routes::channels::channel_operation),
        )
        .route("/api/channels/status", get(misc::channels_status))
        // dag
        .route("/api/dag/status", get(misc::dag_status))
        // logs / activity / sessions
        .route("/api/logs", get(misc::logs))
        .route("/api/activity", get(misc::activity))
        .route("/api/sessions", get(misc::sessions))
        .route(
            "/api/sessions/{id}/messages",
            get(misc::session_messages),
        )
        .route(
            "/api/sessions/{id}/compact",
            post(misc::compact_session),
        )
        .route(
            "/api/sessions/{id}/last-turn",
            get(misc::session_last_turn),
        )
        .route("/api/plans/{session_id}", get(misc::get_plan))
        // groups
        .route("/api/groups", get(groups::list_groups))
        .route("/api/groups/mute", post(groups::mute))
        .route("/api/groups/policy", post(groups::policy))
        // bots
        .route("/api/bots", get(bots::list_bots).post(bots::create_bot))
        .route(
            "/api/bots/active",
            post(bots::set_active)
                .get(bots::active_not_a_bot_id)
                .put(bots::active_not_a_bot_id)
                .delete(bots::active_not_a_bot_id),
        )
        .route(
            "/api/bots/{id}",
            get(bots::get_bot)
                .put(bots::update_bot)
                .delete(bots::delete_bot),
        )
        .route("/api/bots/{id}/message", post(bots::message_bot))
        // Primary Bot designation (design §3.1): owner-only
        // PUT = designate this bot (replacing any previous),
        // DELETE = clear it if this bot holds it. No bot tool can
        // reach this — designation is the owner's alone.
        .route(
            "/api/bots/{id}/primary",
            axum::routing::put(bots::set_bot_primary)
                .delete(bots::unset_bot_primary),
        )
        // Super Agent profile: owner-only PUT applies or removes
        // the whole package (Goal Runner, Initiative override,
        // external-agent dispatch grants) in one call.
        .route(
            "/api/bots/{id}/super-agent",
            axum::routing::put(bots::set_bot_super_agent),
        )
        .route(
            "/api/bots/{id}/machine-grants",
            get(bots::get_machine_grants).put(bots::put_machine_grants),
        )
        .route(
            "/api/bots/{id}/subagent-jobs",
            get(bots::get_bot_subagent_jobs),
        )
        // Initiative-lite: the conversation's one suggestion card
        // (lazy materialization on read) + decision recording.
        // Accept runs NOTHING server-side — the client sends the
        // prompt as a normal turn (see routes::initiative).
        .route(
            "/api/bots/{id}/initiative",
            get(routes::initiative::get_bot_initiative),
        )
        .route(
            "/api/bots/{id}/initiative/{sid}/accept",
            post(routes::initiative::accept_bot_initiative),
        )
        .route(
            "/api/bots/{id}/initiative/{sid}/dismiss",
            post(routes::initiative::dismiss_bot_initiative),
        )
        // Deal Watcher: the bot's price watches + owner-visible
        // price-drop alerts (see routes::price_watches).
        .route(
            "/api/bots/{id}/price-watches",
            get(routes::price_watches::get_bot_price_watches),
        )
        .route(
            "/api/bots/{id}/price-watches/alerts/{alert_id}/seen",
            post(routes::price_watches::mark_price_alert_seen),
        )
        // Proactive Messages: the bot's proactive ledger
        // (owner read; sending is the cron tick's job — see
        // routes::proactive).
        .route(
            "/api/bots/{id}/proactive-messages",
            get(routes::proactive::list_bot_proactive_messages),
        )
        // Goal Runner (P1): per-bot continuation-engine config +
        // today's accounting; run cancellation rides the existing
        // turn-cancel signal (see routes::goal_runner).
        .route(
            "/api/bots/{id}/goal-runner",
            get(routes::goal_runner::get_bot_goal_runner)
                .put(routes::goal_runner::put_bot_goal_runner),
        )
        .route(
            "/api/goal-runner/runs/{id}/cancel",
            post(routes::goal_runner::cancel_goal_run),
        )
        // Scoped repeat guard: owner controls for the blocks the
        // guard raises — clear one denied payment, or clear the
        // soft caps (challenge / no-progress) together.
        .route(
            "/api/bots/{id}/goal-runner/denied-payments/{record_id}",
            delete(routes::goal_runner::delete_denied_payment),
        )
        .route(
            "/api/bots/{id}/goal-runner/clear-blocks",
            post(routes::goal_runner::post_clear_runner_blocks),
        )
        // Shift reports: one durable summary per closed
        // autonomous run (Goal Runner continuations and
        // work-until-done long runs), owner read.
        .route(
            "/api/bots/{id}/shift-reports",
            get(routes::goal_runner::list_bot_shift_reports),
        )
        .route(
            "/api/bots/{id}/shift-reports/{report_id}",
            get(routes::goal_runner::get_bot_shift_report),
        )
        // Work-until-done (P2): start/list a bot's long-budget
        // runs; stop rides the existing turn-cancel signal.
        .route(
            "/api/bots/{id}/long-runs",
            get(routes::long_runs::list_bot_long_runs)
                .post(routes::long_runs::start_bot_long_run),
        )
        // Plan-approval gate (P3): the per-bot opt-in toggle.
        // Parked plans themselves ride /api/approvals.
        .route(
            "/api/bots/{id}/plan-gate",
            get(routes::plan_gate::get_bot_plan_gate)
                .put(routes::plan_gate::put_bot_plan_gate),
        )
        // Goal panel (P6): the bot's live goal — view, edit
        // notes, pause/resume, drop. Runner controls live at
        // /api/bots/{id}/goal-runner (P1).
        .route(
            "/api/bots/{id}/goal",
            get(routes::goals::get_bot_goal).delete(routes::goals::delete_bot_goal),
        )
        .route(
            "/api/bots/{id}/goal/notes",
            axum::routing::put(routes::goals::put_bot_goal_notes),
        )
        .route(
            "/api/bots/{id}/goal/pause",
            post(routes::goals::post_bot_goal_pause),
        )
        .route(
            "/api/long-runs/{id}/stop",
            post(routes::long_runs::stop_long_run),
        )
        .route(
            "/api/long-runs/{id}/resume",
            post(routes::long_runs::resume_long_run),
        )
        .route(
            "/api/desktop/status",
            get(routes::long_runs::desktop_status),
        )
        .route(
            "/api/desktop/kill-switch",
            post(routes::long_runs::desktop_set_kill_switch),
        )
        .route(
            "/api/desktop/permissions",
            put(routes::long_runs::desktop_update_permissions),
        )
        .route(
            "/api/desktop/screenshot",
            post(routes::long_runs::desktop_capture_preview),
        )
        .route(
            "/api/desktop/stream",
            get(routes::long_runs::desktop_stream),
        )
        .route(
            "/api/desktop/elements",
            get(routes::long_runs::desktop_elements),
        )
        .route(
            "/api/desktop/skydive/start",
            post(routes::long_runs::skydive_start),
        )
        .route(
            "/api/desktop/skydive/stop",
            post(routes::long_runs::skydive_stop),
        )
        .route(
            "/api/desktop/skydive/teach",
            post(routes::long_runs::skydive_teach),
        )
        .route(
            "/api/desktop/skydive/status",
            get(routes::long_runs::skydive_status),
        )
        .route("/api/cua/status", get(routes::long_runs::cua_status))
        .route("/api/cua/config", put(routes::long_runs::cua_update_config))
        .route(
            "/api/cua/sandbox/start",
            post(routes::long_runs::cua_start_sandbox),
        )
        .route(
            "/api/cua/sandbox/stop",
            post(routes::long_runs::cua_stop_sandbox),
        )
        .route(
            "/api/bots/{id}/crons",
            get(bots::get_bot_crons).post(bots::create_bot_cron),
        )
        // Event-triggered routines: webhook ingress (auth-exempt —
        // the per-job secret is the credential; see routine_triggers).
        .route(
            "/api/routines/webhook/{token}",
            post(routine_triggers::webhook_receive),
        )
        // Admission at intake (IDEA 2): owner-only accept-mode
        // changes + the decisions read model + binding allowlists.
        .route(
            "/api/bots/{id}/crons/{job_id}/accept-mode",
            axum::routing::put(bots::set_cron_accept_mode),
        )
        // Wave 3 Routines completeness: owner edit / delete /
        // test-run + staged routine drafts.
        .route(
            "/api/bots/{id}/crons/{job_id}",
            axum::routing::patch(bots::patch_bot_cron).delete(bots::delete_bot_cron),
        )
        .route(
            "/api/bots/{id}/crons/{job_id}/test",
            post(bots::test_bot_cron),
        )
        .route(
            "/api/bots/{id}/crons/{job_id}/rotate-webhook-secret",
            post(bots::rotate_cron_webhook_secret),
        )
        .route(
            "/api/bots/{id}/routine-drafts",
            get(routine_drafts::list_bot_routine_drafts),
        )
        .route(
            "/api/bots/{id}/routine-drafts/{draft_id}",
            axum::routing::delete(routine_drafts::delete_bot_routine_draft),
        )
        .route(
            "/api/admission/decisions",
            get(routes::admission::list_decisions),
        )
        .route(
            "/api/channels/{id}/binding/allowed-senders",
            axum::routing::put(routes::channels::set_channel_binding_allowed_senders),
        )
        // Per-bot custom skills (BotPanel Library "add from anywhere")
        .route(
            "/api/bots/{id}/custom-skills",
            get(bot_skills::list_bot_custom_skills),
        )
        .route(
            "/api/bots/{id}/custom-skills/preview",
            post(bot_skills::preview_bot_custom_skill),
        )
        .route(
            "/api/bots/{id}/custom-skills/install",
            post(bot_skills::install_bot_custom_skill),
        )
        .route(
            "/api/bots/{id}/custom-skills/install-oneclick",
            post(bot_skills::install_bot_custom_skill_oneclick),
        )
        .route(
            "/api/bots/{id}/custom-skills/{name}/enabled",
            post(bot_skills::set_bot_custom_skill_enabled),
        )
        .route(
            "/api/bots/{id}/custom-skills/{name}",
            axum::routing::delete(bot_skills::remove_bot_custom_skill),
        )
        .route("/api/bots/{id}/memory", get(bots::get_bot_memory))
        .route(
            "/api/bots/{id}/memory/{fact_id}",
            axum::routing::delete(bots::delete_bot_memory_fact),
        )
        .route("/api/bots/{id}/lessons", get(bots::get_bot_lessons))
        .route(
            "/api/bots/{id}/lessons/{lesson_id}/approve",
            post(bots::approve_bot_lesson),
        )
        .route(
            "/api/bots/{id}/lessons/{lesson_id}/reject",
            post(bots::reject_bot_lesson),
        )
        .route(
            "/api/bots/{id}/lessons/{lesson_id}",
            axum::routing::delete(bots::delete_bot_lesson),
        )
        .route("/api/bots/{id}/learning", post(bots::set_bot_learning))
        .route(
            "/api/bot-templates",
            get(bot_templates::list_bot_templates),
        )
        .route(
            "/api/bot-templates/publish",
            post(bot_templates::publish_bot_template),
        )
        .route(
            "/api/bot-templates/{key}/use",
            post(bot_templates::use_bot_template),
        )
        // Community bot catalog (Marketplace Đường A): the listing
        // key contains a slash, so package/install endpoints take
        // the key in the query/body, not the path.
        .route(
            "/api/bot-templates/package",
            get(bot_catalog::get_bot_template_package),
        )
        .route(
            "/api/bot-templates/use-community",
            post(bot_catalog::use_community_bot_template),
        )
        .route(
            "/api/bot-templates/export-package",
            post(bot_catalog::export_bot_template_package),
        )
        .route(
            "/api/bot-templates/apply-update",
            post(bot_catalog::apply_bot_marketplace_update),
        )
        .route(
            "/api/bots/{id}/marketplace",
            get(bot_catalog::get_bot_marketplace),
        )
        .route(
            "/api/bots/{id}/marketplace-update",
            get(bot_catalog::get_bot_marketplace_update),
        )
        // Message feedback (like/dislike per message id)
        .route(
            "/api/messages/{message_id}/feedback",
            get(message_feedback::get_message_feedback)
                .post(message_feedback::post_message_feedback),
        )
        // MCP servers
        .route(
            "/api/mcp/servers",
            get(mcp::list_mcp_servers).put(mcp::put_mcp_servers),
        )
        .route("/api/mcp/servers/export", get(mcp::export_mcp_servers))
        .route(
            "/api/mcp/servers/{name}",
            axum::routing::delete(mcp::delete_mcp_server).put(mcp::put_mcp_server),
        )
        .route(
            "/api/mcp/servers/{name}/refresh",
            post(mcp::refresh_mcp_server),
        )
        .route(
            "/api/mcp/servers/{name}/health",
            post(mcp::health_mcp_server),
        )
        .route(
            "/api/mcp/servers/{name}/log",
            get(mcp::get_mcp_server_log),
        )
        .route("/api/mcp/dias-server", get(mcp::dias_server))
        .route(
            "/api/mcp/facebook-personal-server",
            get(mcp::facebook_personal_server),
        )
        // MCP Phase 1: catalog / import / install / tools / approval
        .route("/api/mcp/catalog", get(mcp::get_mcp_catalog))
        .route("/api/mcp/catalog/refresh", post(mcp::refresh_mcp_catalog))
        // MCP OAuth (hosted servers): connect flow — the callback
        // is auth-exempt (a vendor browser redirect carries no
        // local credential); see server/auth.rs::auth_exempt_path.
        .route("/api/mcp/oauth/url", get(mcp_oauth::mcp_oauth_url))
        .route("/api/mcp/oauth/callback", get(mcp_oauth::mcp_oauth_callback))
        .route("/api/mcp/oauth/client", post(mcp_oauth::mcp_oauth_client))
        .route("/api/mcp/import/preview", post(mcp::preview_mcp_import))
        .route("/api/mcp/validate", post(mcp::validate_mcp_server))
        .route("/api/mcp/install", post(mcp::install_mcp_server))
        .route("/api/mcp/install/preflight", post(mcp::preflight_mcp_install))
        .route("/api/mcp/install/oneclick", post(mcp::install_mcp_oneclick))
        .route("/api/mcp/registry/search", get(mcp::search_mcp_registry))
        .route("/api/plugins/preview", post(routes::plugin_packages::preview_plugin_package))
        .route("/api/plugins/install", post(routes::plugin_packages::install_plugin_package))
        .route(
            "/api/mcp/servers/{name}/tools",
            get(mcp::get_mcp_server_tools),
        )
        .route(
            "/api/mcp/servers/{name}/approval",
            get(mcp::get_mcp_server_approval),
        )
        .route(
            "/api/mcp/servers/{name}/approve",
            post(mcp::approve_mcp_server),
        )
        // bot groups (multi-bot chat rooms)
        .route(
            "/api/bot-groups",
            get(bot_groups::list_bot_groups).post(bot_groups::create_bot_group),
        )
        .route(
            "/api/bot-groups/{id}",
            get(bot_groups::get_bot_group).delete(bot_groups::delete_bot_group),
        )
        .route(
            "/api/bot-groups/{id}/bots",
            post(bot_groups::add_bot_to_group),
        )
        .route(
            "/api/bot-groups/{id}/bots/{bot_id}",
            delete(bot_groups::remove_bot_from_group),
        )
        .route(
            "/api/bot-groups/{id}/messages",
            delete(bot_groups::clear_bot_group_messages),
        )
        .route(
            "/api/bot-groups/{id}/message",
            post(bot_groups::post_group_message),
        )
        .route(
            "/api/bot-groups/{id}/chief",
            put(bot_groups::set_group_chief),
        )
        .route(
            "/api/bot-groups/{id}/messages/{msg_id}/reactions",
            post(bot_groups::toggle_message_reaction),
        )
        .route("/api/bot-groups/{id}/dms", get(bot_groups::list_group_dms))
        // Group sunset: "Continue with a Bot" + sidebar visibility.
        .route(
            "/api/bot-groups/{id}/continue",
            post(bot_groups::continue_bot_group),
        )
        .route(
            "/api/bot-groups/{id}/hidden",
            post(bot_groups::set_bot_group_hidden),
        )
        .route("/api/bot-dms", get(bot_groups::list_global_dms))
        .route(
            "/api/settings/messaging-between-bots",
            get(bot_groups::get_messaging_between_bots).put(bot_groups::set_messaging_between_bots),
        )
        // Attention economy (IDEA 3): owner-visible policy config
        // + computed effective per-channel ceilings.
        .route(
            "/api/settings/attention",
            get(misc::get_attention_settings).put(misc::put_attention_settings),
        )
        // Initiative-lite: the global default (per-bot overrides
        // ride the bot record's `initiative_enabled` field).
        .route(
            "/api/settings/initiative",
            get(misc::get_initiative_settings).put(misc::put_initiative_settings),
        )
        // Proactive Messages: the global default + daily cap
        // (per-bot overrides ride the bot record's
        // `proactive_enabled` field via PUT /api/bots/{id}).
        .route(
            "/api/settings/proactive",
            get(misc::get_proactive_settings).put(misc::put_proactive_settings),
        )
        .route(
            "/api/settings/user-location-auto",
            get(bot_groups::get_user_location_auto)
                .put(bot_groups::set_user_location_auto)
                .delete(bot_groups::delete_user_location_auto),
        )
        // providers
        .route("/api/providers", get(providers::list_providers))
        .route("/api/providers/config", post(providers::save_config))
        .route("/api/providers/test", post(providers::test_connection))
        .route("/api/providers/test-config", post(providers::test_config))
        .route("/api/providers/{provider}/models", get(providers::discover_provider_models))
        .route("/api/usage/summary", get(routes::usage::get_summary))
        .route("/api/usage/bot", get(routes::usage::get_bot_usage))
        .route("/api/usage/plan", get(routes::usage::get_plan))
        .route(
            "/api/providers/ollama/status",
            get(providers::ollama_status),
        )
        // Antigravity OAuth (Google account)
        .route(
            "/api/providers/antigravity/auth-url",
            get(providers::antigravity_auth_url),
        )
        .route(
            "/api/providers/antigravity/callback",
            get(providers::antigravity_callback),
        )
        .route(
            "/api/providers/antigravity/status",
            get(providers::antigravity_status),
        )
        .route(
            "/api/providers/antigravity/disconnect",
            post(providers::antigravity_disconnect),
        )
        // Generic OAuth (claude-oauth, codex-oauth, gemini-oauth)
        .route(
            "/api/oauth/{provider}/auth-url",
            get(routes::oauth::auth_url),
        )
        .route(
            "/api/oauth/{provider}/callback",
            get(routes::oauth::callback),
        )
        .route("/api/oauth/{provider}/status", get(routes::oauth::status))
        .route(
            "/api/oauth/{provider}/disconnect",
            post(routes::oauth::disconnect),
        )
        // combos (9Router-style model fallback chains)
        .route("/api/combos", get(combos::list_combos).put(combos::replace_combos))
        // durable tickets (IDEA 1): accepted channel/routine work,
        // incl. the needs-human surface actions
        // unified read-only view over subagent jobs, MCP tasks,
        // routines, shell jobs and meeting watches
        .route("/api/tasks", get(routes::tasks::list_tasks))
        .route("/api/tickets", get(routes::tickets::list_tickets))
        .route("/api/tickets/{id}", get(routes::tickets::get_ticket))
        .route("/api/tickets/{id}/requeue", post(routes::tickets::requeue_ticket))
        .route("/api/tickets/{id}/discard", post(routes::tickets::discard_ticket))
        // approval gate (Ask-first / Allow rules for consequential tools)
        .route("/api/approvals", get(routes::approvals::list_approvals))
        .route("/api/approvals/decide", post(routes::approvals::decide_approval))
        .route("/api/approvals/revoke", post(routes::approvals::revoke_approval))
        .route("/api/approvals/answer", post(routes::approvals::answer_approval_question))
        .route("/api/approvals/auto-review", get(routes::approvals::get_auto_review).put(routes::approvals::put_auto_review))
        // bot browser: live view (SSE), viewer input/control, pool
        // status, saved-login vault (Bot Browser v2)
        .route("/api/browser/view", get(routes::browser::view_stream))
        .route("/api/browser/view/input", post(routes::browser::view_input))
        .route("/api/browser/control", post(routes::browser::control))
        .route("/api/browser/status", get(routes::browser::status))
        .route(
            "/api/browser/logins",
            get(routes::browser::list_logins).post(routes::browser::save_login),
        )
        .route(
            "/api/browser/logins/{host}",
            axum::routing::delete(routes::browser::delete_login),
        )
        // speech: composer dictation + read-aloud, thin wrappers
        // over the speech tools (tools::speech)
        .route("/api/speech/status", get(routes::speech::status))
        .route("/api/speech/transcribe", post(routes::speech::transcribe))
        .route("/api/speech/speak", post(routes::speech::speak))
        // dias_proxy observability
        .route("/api/proxy/stats", get(proxy::stats))
        .route("/api/proxy/logs", get(proxy::logs))
        // connectors (external service integrations)
        .route("/api/connectors", get(connectors::list))
        .route("/api/connectors/{id}/connect", post(connectors::connect))
        .route("/api/connectors/{id}/token", post(connectors::token))
        .route(
            "/api/connectors/{id}/disconnect",
            post(connectors::disconnect),
        )
        // password login (IMAP/SMTP email) — static segment wins over {id}
        .route("/api/connectors/email/connect", post(connectors::email_connect))
        // one-click OAuth (browser) flow
        .route(
            "/api/connectors/{id}/oauth/config",
            get(connectors::oauth_config_status).post(connectors::save_oauth_config),
        )
        .route("/api/connectors/{id}/oauth/url", get(connectors::oauth_url))
        .route(
            "/api/connectors/{id}/oauth/callback",
            get(connectors::oauth_callback),
        )
        // marketplace
        .route("/api/marketplace", get(marketplace::catalog))
        .route(
            "/api/marketplace/installed",
            get(marketplace::installed),
        )
        .route("/api/marketplace/install", post(marketplace::install))
        .route(
            "/api/marketplace/uninstall",
            post(marketplace::uninstall),
        )
        // ssh host book
        .route("/api/ssh/hosts", get(ssh::list_hosts))
        .route("/api/ssh/hosts", post(ssh::create_host_route))
        .route("/api/ssh/hosts/{id}", put(ssh::update_host_route))
        .route("/api/ssh/hosts/{id}", delete(ssh::delete_host_route))
        .route("/api/ssh/hosts/{id}/test", post(ssh::test_host_route))
        .route("/api/ssh/hosts/{id}/trust-key", post(ssh::trust_key_route))
        .route("/api/ssh/import-config", post(ssh::import_config_route))
        // external agent book (crate dias_agents)
        .route("/api/agents", get(agents::list_agents))
        .route("/api/agents", post(agents::create_agent_route))
        .route("/api/agents/presets", get(agents::list_presets))
        .route("/api/agents/{id}", put(agents::update_agent_route))
        .route("/api/agents/{id}", delete(agents::delete_agent_route))
        .fallback(not_found)
        // The default 2 MiB body limit is disabled: JsonBody enforces the
        // Python-compatible 1 MiB cap with the exact {"error"} shape.
        .layer(axum::extract::DefaultBodyLimit::disable())
        .layer(auth_layer)
        .layer(cors_layer())
        .with_state(state)
}

/// Serve the API on 127.0.0.1 (localhost-only, like Python).
///
/// Every non-exempt `/api/*` route requires the per-install token
/// (`Authorization: Bearer <token>` / `X-Dias-Token: <token>`, from
/// `$DIAS_HOME/.api_token`) regardless of Origin; the only exemptions
/// are health/version probes, browser OAuth callbacks, platform
/// webhooks, and routine webhooks (see [`auth`]).
///
/// Port comes from the `DIAS_API_PORT` env var (default 18080); use
/// [`serve_on_port`] when the port is already known.
pub async fn serve(port: u16, state: AppState) {
    serve_on_port(port, state).await
}

/// MCP catalog startup: install the last-good remote catalog
/// cache (if any) as the effective catalog, then kick off a
/// background refresh from the first-party DiasMarketplace repo.
/// Only called from the real serve paths — never from AppState
/// construction (tests build states freely) — and the network
/// refresh is detached, so startup never blocks on it. A failed
/// refresh leaves the cache/embedded catalog serving.
fn init_mcp_catalog() {
    let home = state::dias_home_dir();
    dias_mcp::catalog_remote::load_catalog_cache(&home);
    tokio::spawn(async move {
        let report = dias_mcp::catalog_remote::refresh(&home).await;
        if report.ok {
            eprintln!(
                "[dias-core] mcp catalog refreshed: source={} entries={}",
                report.source, report.entries
            );
        } else {
            eprintln!(
                "[dias-core] mcp catalog refresh failed, keeping {} catalog: {}",
                report.source,
                report.errors.join("; ")
            );
        }
    });
}

/// Serve on an explicit port.
pub async fn serve_on_port(port: u16, state: AppState) {
    // The real bound port, so routes building OAuth redirect URIs use the
    // server's own address instead of the request's Host header.
    let mut state = state;
    state.api_port = port;
    crate::connectors::set_bound_api_port(port);
    // MCP catalog: last-good cache + background remote refresh —
    // same real-serve-path gating.
    init_mcp_catalog();
    // Community bot catalog (Marketplace Đường A): background
    // bots.json refresh — same real-serve-path gating; startup
    // never blocks on the network.
    routes::bot_catalog::spawn_initial_refresh(state.storage.clone());
    // Secret-egress shield (GĐ1, known-value SecretSet): build the
    // global set from the on-disk stores once at startup — same
    // real-serve-path gating. Sync + best-effort (a corrupt store is
    // skipped, never fatal). Refresh triggers at store-mutation points
    // land with the shield's integration into the broker/react paths.
    crate::security::secret_shield::refresh_shield();
    // Q6-A: scrub card numbers out of facts already stored in
    // bot_memory.json (older builds wrote them verbatim). Runs every
    // boot, idempotent and cheap; rewrites the file only when a fact
    // actually changed. Counts only — no values in the log. The
    // write path and the model-facing read paths scrub independently
    // of this sweep, so a missed sweep (e.g. the Tauri
    // `spawn_server` path below, which has no refresh_shield call
    // either) never exposes a card to the model.
    {
        let (scanned, changed) = crate::tools::memory::sweep_memory_file_at(
            &crate::server::state::dias_home_dir().join("bot_memory.json"),
        );
        if scanned > 0 {
            eprintln!(
                "[dias-core] memory sweep: scanned {scanned} facts, redacted {changed}"
            );
        }
    }
    // Cron scheduler for bot jobs — only from the real serve paths,
    // never from AppState construction (tests build states freely).
    crate::server::cron::start_scheduler(state.clone());
    // Job store boot housekeeping (leftover `running` jobs become
    // `interrupted`) — same real-serve-path gating.
    crate::harness::subagent::warm_global_store();
    // Goal Runner boot reconciliation (P1): continuation runs the
    // previous process left `running` become `interrupted`.
    crate::server::goal_runner::reconcile_goal_runner();
    // Super Agent boot migration: legacy bots (no profile flag)
    // are upgraded to Super exactly once; an owner's OFF is never
    // overridden.
    crate::server::super_agent::migrate_super_agents_at_boot(&state);
    // Work-until-done & background subagent boot recovery: resume
    // eligible runs/jobs with their remaining budget and persisted plan,
    // and settle exhausted or over-cap ones to `interrupted`.
    crate::server::long_runs::resume_or_reconcile_at_boot(&state);
    crate::server::long_runs::resume_boot_subagents(&state);
    // Bot-to-bot DM boot reconciliation (Primary Bot design §3.5):
    // DM rows the previous process left `pending` past the
    // recipient leash become `timeout`.
    routes::bot_groups::reconcile_stale_dms_at_boot(&state);
    // Meeting watches never survive a restart: sessions the index
    // still calls active become `interrupted`, notes kept.
    crate::tools::meeting::reconcile_on_boot();
    crate::tools::crawl::warm_crawl_job_store();
    // Portable Node.js runtime: provisioned automatically in the
    // background so npx-based MCP servers work out of the box — no
    // installer UI, no user action.
    {
        let mcp = state.mcp.clone();
        tokio::spawn(async move {
            mcp.install_node().await;
        });
        let mcp = state.mcp.clone();
        tokio::spawn(async move {
            mcp.install_uv().await;
        });
    }
    // Channel auto-reply runner — same real-serve-path gating. The
    // handle is dropped on purpose: the loop is detached and lives
    // for the process lifetime (this path serves until exit anyway).
    let _runner = crate::server::channel_runner::spawn(state.clone());
    // Ticket pump (IDEA 1): boot recovery + due-ticket re-drive — same gating.
    let _ticket_pump = crate::server::tickets::spawn_pump(state.clone());
    // BBP bridge supervisor (§9) — ADDED alongside the Tauri Zalo
    // launcher, which stays untouched and functional (Amendment A):
    // the supervisor adopts the bridge the launcher (or anyone)
    // spawned via its endpoint file, and only spawns one itself when
    // nothing external provides it.
    let _bridge_supervisors = crate::server::bridges::spawn_supervisors(state.clone());
    let app = router(state);
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let listener = match tokio::net::TcpListener::bind(addr).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("[dias-core] failed to bind {addr}: {e}");
            return;
        }
    };
    eprintln!("[dias-core] Dias core API listening on http://127.0.0.1:{port}");
    if let Err(e) = axum::serve(listener, app).await {
        eprintln!("[dias-core] server error: {e}");
    }
}

/// Resolve the listen port: `DIAS_API_PORT` env var, default 18080
/// (mirrors Python's `DEFAULT_PORT`).
pub fn resolve_port() -> u16 {
    std::env::var("DIAS_API_PORT")
        .ok()
        .and_then(|v| v.parse::<u16>().ok())
        .unwrap_or(18080)
}

// ---------------------------------------------------------------------------
// In-process embedding (Tauri desktop)
//
// The desktop shell embeds dias-core directly instead of spawning a
// `dias-backend` sidecar binary or a `python3 gateway/api.py` process.
// ---------------------------------------------------------------------------

/// Handle to a dias-core server running as a background tokio task inside the
/// host process.
///
/// Dropping the handle signals graceful shutdown and aborts the task, so the
/// port is released even if [`ServerHandle::shutdown`] was never called
/// (e.g. the host exited through an unusual path).
pub struct ServerHandle {
    shutdown_tx: Option<tokio::sync::oneshot::Sender<()>>,
    task: tokio::task::JoinHandle<()>,
    alive: Arc<AtomicBool>,
}

impl ServerHandle {
    /// True while the background serving task has not exited.
    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    /// Ask the server to stop gracefully and release the port.
    /// Fire-and-forget: returns immediately; the task winds down in the
    /// background. The `Drop` impl aborts the task if it lingers.
    pub fn shutdown(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        self.task.abort();
    }
}

/// Bind `127.0.0.1:port` and serve the v1 API in a background tokio task.
///
/// Unlike [`serve`], the bind happens *before* returning: `Ok` means the port
/// is held and the server is accepting connections; `Err` carries the bind
/// failure (e.g. "address already in use") so the embedder can report it.
///
/// Must be called from within a Tokio runtime (e.g. via
/// `tauri::async_runtime::block_on` from a sync context).
pub async fn spawn_server(port: u16, state: AppState) -> Result<ServerHandle, String> {
    // The real bound port, so routes building OAuth redirect URIs use the
    // server's own address instead of the request's Host header.
    let mut state = state;
    state.api_port = port;
    crate::connectors::set_bound_api_port(port);
    // Publish this boot's identity for port adoption: the embedder only
    // adopts a port listener whose /api/health `instance_id` matches this
    // file. Written before the socket binds so a concurrent adopter never
    // sees a half-started server as "ours" without the matching id.
    // Best-effort: a failed write only weakens adoption checks, it must not
    // stop the server.
    let instance_id = state.instance_id.clone();
    // MCP catalog: last-good cache + background remote refresh —
    // same real-serve-path gating as `serve_on_port`.
    init_mcp_catalog();
    // Community bot catalog (Marketplace Đường A) — same gating.
    routes::bot_catalog::spawn_initial_refresh(state.storage.clone());
    // Cron scheduler for bot jobs — same real-serve-path gating as
    // `serve_on_port`.
    crate::server::cron::start_scheduler(state.clone());
    crate::harness::subagent::warm_global_store();
    crate::server::goal_runner::reconcile_goal_runner();
    // Super Agent boot migration — same gating as serve_on_port.
    crate::server::super_agent::migrate_super_agents_at_boot(&state);
    crate::server::long_runs::resume_or_reconcile_at_boot(&state);
    crate::server::long_runs::resume_boot_subagents(&state);
    // Bot-to-bot DM boot reconciliation — same gating as serve_on_port.
    routes::bot_groups::reconcile_stale_dms_at_boot(&state);
    crate::tools::meeting::reconcile_on_boot();
    crate::tools::crawl::warm_crawl_job_store();
    // Portable Node.js runtime: provisioned automatically in the
    // background so npx-based MCP servers work out of the box — no
    // installer UI, no user action.
    {
        let mcp = state.mcp.clone();
        tokio::spawn(async move {
            mcp.install_node().await;
        });
        let mcp = state.mcp.clone();
        tokio::spawn(async move {
            mcp.install_uv().await;
        });
    }
    // Channel auto-reply runner — same gating. Detached like the cron
    // scheduler: when the embedder drops the ServerHandle the whole
    // process is going away, and the task dies with it.
    let _runner = crate::server::channel_runner::spawn(state.clone());
    // Ticket pump (IDEA 1): boot recovery + due-ticket re-drive — same gating.
    let _ticket_pump = crate::server::tickets::spawn_pump(state.clone());
    // BBP bridge supervisor (§9) — same gating and Amendment A note
    // as in `serve_on_port`: additive beside the Tauri launcher.
    let _bridge_supervisors = crate::server::bridges::spawn_supervisors(state.clone());
    let app = router(state);
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|e| format!("failed to bind {addr}: {e}"))?;
    if let Err(e) = state::atomic_write_secret(&state::dias_home_dir(), ".backend_id", &instance_id)
    {
        eprintln!("[dias-core] warning: could not write .backend_id: {e}");
    }
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    let alive = Arc::new(AtomicBool::new(true));
    let alive_task = Arc::clone(&alive);
    let task = tokio::spawn(async move {
        eprintln!("[dias-core] Dias core API listening on http://127.0.0.1:{port}");
        let result = axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let _ = shutdown_rx.await;
            })
            .await;
        if let Err(e) = result {
            eprintln!("[dias-core] server error: {e}");
        }
        eprintln!("[dias-core] server on port {port} stopped");
        alive_task.store(false, Ordering::SeqCst);
    });
    Ok(ServerHandle {
        shutdown_tx: Some(shutdown_tx),
        task,
        alive,
    })
}

// ---------------------------------------------------------------------------
// Tests: API auth, CORS, Content-Type enforcement.
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::{to_bytes, Body};
    use tower::ServiceExt;

    const TEST_TOKEN: &str = "test-token-for-auth-middleware";

    fn test_router() -> Router {
        router_with_token(AppState::with_defaults(), TEST_TOKEN.to_string())
    }

    async fn call(
        router: Router,
        method: &str,
        uri: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) -> (StatusCode, Vec<u8>) {
        let mut builder = Request::builder().method(method).uri(uri);
        for (k, v) in headers {
            builder = builder.header(*k, *v);
        }
        let req = builder.body(Body::from(body.to_string())).unwrap();
        let res = router.oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = to_bytes(res.into_body(), usize::MAX).await.unwrap().to_vec();
        (status, bytes)
    }

    fn evil() -> (&'static str, &'static str) {
        ("origin", "https://evil.com")
    }

    #[tokio::test]
    async fn api_error_serializes_code_only_when_present() {
        // The `{"error": ...}` contract shape is unchanged for the
        // errors that carry no code; a coded error adds exactly one
        // sibling field the desktop maps to localized copy.
        async fn body_of(err: ApiError) -> Value {
            let res = err.into_response();
            let bytes = to_bytes(res.into_body(), usize::MAX).await.unwrap();
            serde_json::from_slice(&bytes).unwrap()
        }
        let v = body_of(
            ApiError::bad_request("session_id must belong to this bot")
                .with_code("session_bot_mismatch"),
        )
        .await;
        assert_eq!(
            v,
            serde_json::json!({
                "error": "session_id must belong to this bot",
                "code": "session_bot_mismatch"
            })
        );
        let v = body_of(ApiError::bad_request("plain failure")).await;
        assert_eq!(v, serde_json::json!({"error": "plain failure"}));
    }

    #[tokio::test]
    async fn evil_origin_without_token_gets_401() {
        let (status, body) = call(
            test_router(),
            "POST",
            "/api/tools/run",
            &[evil(), ("content-type", "application/json")],
            "{}",
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let v: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v, serde_json::json!({"error": "unauthorized"}));
    }

    #[tokio::test]
    async fn bearer_token_is_accepted() {
        let (status, _) = call(
            test_router(),
            "POST",
            "/api/tools/run",
            &[
                evil(),
                ("content-type", "application/json"),
                ("authorization", &format!("Bearer {TEST_TOKEN}")),
            ],
            "{}",
        )
        .await;
        assert_ne!(status, StatusCode::UNAUTHORIZED, "valid Bearer token must pass auth");
        assert_ne!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }

    // --- Secret-egress GĐ0 (audit E13): /api/tools/run loopback chain ---

    #[tokio::test]
    async fn tools_run_without_origin_or_token_gets_401() {
        // The bot-shell loopback shape: `curl` sends no Origin and no
        // token. The no-Origin bypass must NOT cover this route.
        let (status, _) = call(
            test_router(),
            "POST",
            "/api/tools/run",
            &[("content-type", "application/json")],
            r#"{"tool": "uuid_new"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        // Scope discipline: the bypass still covers the rest of the
        // API — a no-Origin health check stays open.
        let (status, _) = call(test_router(), "GET", "/api/health", &[], "").await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn tools_run_with_valid_token_executes_harmless_tool() {
        // (g2) The token-authenticated path still executes — the
        // desktop/scripts contract for legitimate callers with the
        // per-install token is preserved.
        let bearer = format!("Bearer {TEST_TOKEN}");
        let (status, body) = call(
            test_router(),
            "POST",
            "/api/tools/run",
            &[("content-type", "application/json"), ("authorization", &bearer)],
            r#"{"tool": "uuid_new"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let v: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["ok"], true, "harmless tool must run: {v}");
    }

    #[tokio::test]
    async fn tools_run_trusted_origin_without_token_gets_401() {
        // Secret-shield F1 (converts the GĐ0-era test that pinned
        // "Origin alone suffices" for this route): a trusted Origin
        // NO LONGER passes auth for /api/tools/run — any local process
        // can forge that header (the reviewer read .api_token,
        // providers.json and channels/telegram.json raw that way).
        // The desktop ToolManager now sends the per-install token
        // (Tauri `api_token` command / vite dev token — see
        // `server::auth` module doc). Token-mandatory is scoped to
        // THIS route only.
        for origin in [
            "tauri://localhost",
            "https://tauri.localhost",
            "http://localhost:5173",
            "http://127.0.0.1:18080",
        ] {
            let (status, body) = call(
                test_router(),
                "POST",
                "/api/tools/run",
                &[("origin", origin), ("content-type", "application/json")],
                "{}",
            )
            .await;
            assert_eq!(
                status,
                StatusCode::UNAUTHORIZED,
                "origin {origin} without a token must be 401 on /api/tools/run"
            );
            let v: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(v, serde_json::json!({"error": "unauthorized"}));
        }
        // Global gate (auth-tighten): the trusted-Origin bypass is
        // gone for EVERY owner route — the tool LIST now also 401s
        // token-less, and answers with the token.
        let (status, _) = call(
            test_router(),
            "GET",
            "/api/tools",
            &[("origin", "tauri://localhost")],
            "",
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "GET /api/tools is token-gated now");
        let (status, _) = call(
            test_router(),
            "GET",
            "/api/tools",
            &[("authorization", &format!("Bearer {TEST_TOKEN}"))],
            "",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "GET /api/tools answers with the token");
    }

    #[tokio::test]
    async fn tools_run_forged_origin_file_read_store_gets_401() {
        // The F1 exploit shape, verbatim: a forged trusted Origin, NO
        // token, file_read aimed at a store file ($DIAS_HOME shape).
        // Pre-fix this returned the RAW secret; now auth refuses it
        // before any tool runs.
        let (status, body) = call(
            test_router(),
            "POST",
            "/api/tools/run",
            &[
                ("origin", "http://localhost:5173"),
                ("content-type", "application/json"),
            ],
            r#"{"tool": "file_read", "args": {"path": "/home/user/.dias/providers.json"}}"#,
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let v: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v, serde_json::json!({"error": "unauthorized"}));
    }

    // --- IDEA 2 review F1: admission-config writes are token-mandatory ---

    #[tokio::test]
    async fn admission_config_writes_without_token_get_401() {
        // The reviewer's live attacks, at route level: no Origin at
        // all (the raw-curl / shell_run shape) and a forged trusted
        // Origin must BOTH 401 on every admission-config write path,
        // while non-admission writes on the same general routes keep
        // the bypass.
        let forged = ("origin", "http://localhost:5173");
        let ct = ("content-type", "application/json");
        for headers in [&[ct][..], &[ct, forged][..]] {
            // Dedicated accept-mode route.
            let (status, _) = call(
                test_router(),
                "PUT",
                "/api/bots/b1/crons/cron_x/accept-mode",
                headers,
                r#"{"accept_mode": "off"}"#,
            )
            .await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "accept-mode PUT must 401 without a token");
            // Dedicated binding allowlist route.
            let (status, _) = call(
                test_router(),
                "PUT",
                "/api/channels/telegram/binding/allowed-senders",
                headers,
                r#"{"senders": [{"channel": "telegram", "sender_id": "@mallory"}]}"#,
            )
            .await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "allowed-senders PUT must 401 without a token");
            // General bot patch, admission key present.
            let (status, _) = call(
                test_router(),
                "PUT",
                "/api/bots/b1",
                headers,
                r#"{"sender_allowlist": [{"channel": "telegram", "sender_id": "@mallory"}]}"#,
            )
            .await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "bot patch with sender_allowlist must 401 without a token");
            // Routine create carrying an accept_mode.
            let (status, _) = call(
                test_router(),
                "POST",
                "/api/bots/b1/crons",
                headers,
                r#"{"prompt": "p", "trigger": {"kind": "channel_message", "channel": "telegram"}, "accept_mode": "off"}"#,
            )
            .await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "cron create with accept_mode must 401 without a token");
        }
        // Global gate (auth-tighten): the admission granularity is
        // subsumed — non-admission writes on the SAME general routes
        // are token-gated too, exactly like every owner route.
        for (method, uri, body) in [
            ("PUT", "/api/bots/b1", r#"{"name": "renamed"}"#),
            ("POST", "/api/bots/b1/crons", r#"{}"#),
            ("POST", "/api/bots/b1/crons", r#"{"accept_mode": null}"#),
        ] {
            let (status, _) = call(test_router(), method, uri, &[ct], body).await;
            assert_eq!(
                status,
                StatusCode::UNAUTHORIZED,
                "{method} {uri} must 401 without a token under the global gate"
            );
        }
        // And a valid token passes the gate on the dedicated route
        // (the handler then 404s the unknown job — auth let it in).
        let bearer = format!("Bearer {TEST_TOKEN}");
        let (status, _) = call(
            test_router(),
            "PUT",
            "/api/bots/b1/crons/cron_x/accept-mode",
            &[ct, ("authorization", bearer.as_str())],
            r#"{"accept_mode": "off"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "valid token must pass the admission gate");
    }

    #[tokio::test]
    async fn admission_config_token_flow_persists_attacks_do_not() {
        // Full route-level flow on a throwaway DIAS_HOME: the
        // desktop path (valid token attached) works end to end,
        // while the reviewer's no-token attacks change nothing.
        use crate::security::secret_shield::SHIELD_ENV_LOCK;
        let _guard = SHIELD_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let prev_home = std::env::var("DIAS_HOME").ok();
        std::env::set_var("DIAS_HOME", dir.path());
        let ct = ("content-type", "application/json");
        let bearer = format!("Bearer {TEST_TOKEN}");
        let auth = ("authorization", bearer.as_str());

        // Create a bot + a channel routine (accept_mode=observe on
        // create), all with the token — the desktop flow.
        let (status, body) = call(
            test_router(),
            "POST",
            "/api/bots",
            &[ct, auth],
            r#"{"name": "Gate Flow Bot"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "create bot: {}", String::from_utf8_lossy(&body));
        let v: Value = serde_json::from_slice(&body).unwrap();
        let bot_id = v["bot"]["id"].as_str().unwrap().to_string();
        let (status, body) = call(
            test_router(),
            "POST",
            &format!("/api/bots/{bot_id}/crons"),
            &[ct, auth],
            r#"{"prompt": "react", "trigger": {"kind": "channel_message", "channel": "telegram"}, "accept_mode": "observe"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "create cron: {}", String::from_utf8_lossy(&body));
        let v: Value = serde_json::from_slice(&body).unwrap();
        let job_id = v["cron"]["id"].as_str().unwrap().to_string();
        assert_eq!(v["cron"]["accept_mode"], "observe");

        // ATTACK 1 (review A2 shape): no Origin, no token — flip the
        // accept mode off. Must 401 and change nothing.
        let (status, _) = call(
            test_router(),
            "PUT",
            &format!("/api/bots/{bot_id}/crons/{job_id}/accept-mode"),
            &[ct],
            r#"{"accept_mode": "off"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        // ATTACK 2 (review A3 shape): forged trusted Origin, no
        // token — replace the bot allowlist with an attacker's.
        let (status, _) = call(
            test_router(),
            "PUT",
            &format!("/api/bots/{bot_id}"),
            &[ct, ("origin", "http://localhost:5173")],
            r#"{"sender_allowlist": [{"channel": "telegram", "sender_id": "@mallory"}]}"#,
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        // ATTACK 3: binding allowlist, no token.
        let (status, _) = call(
            test_router(),
            "PUT",
            "/api/channels/telegram/binding/allowed-senders",
            &[ct],
            r#"{"senders": [{"channel": "telegram", "sender_id": "@mallory"}]}"#,
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        // Nothing moved: mode still observe, allowlist still empty.
        let (status, body) = call(
            test_router(),
            "GET",
            &format!("/api/bots/{bot_id}/crons"),
            &[auth],
            "",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let v: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["crons"][0]["accept_mode"], "observe", "attack must not persist: {v}");
        let (status, body) = call(test_router(), "GET", &format!("/api/bots/{bot_id}"), &[auth], "").await;
        assert_eq!(status, StatusCode::OK);
        let v: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            v["bot"]["sender_allowlist"],
            serde_json::json!([]),
            "attack must not persist: {v}"
        );

        // Desktop path: the same writes WITH the token succeed and
        // persist.
        let (status, body) = call(
            test_router(),
            "PUT",
            &format!("/api/bots/{bot_id}/crons/{job_id}/accept-mode"),
            &[ct, auth],
            r#"{"accept_mode": "off"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "token accept-mode: {}", String::from_utf8_lossy(&body));
        let v: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["cron"]["accept_mode"], "off");
        let (status, body) = call(
            test_router(),
            "PUT",
            &format!("/api/bots/{bot_id}"),
            &[ct, auth],
            r#"{"sender_allowlist": [{"channel": "telegram", "sender_id": "@amy"}]}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "token allowlist: {}", String::from_utf8_lossy(&body));
        let v: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            v["bot"]["sender_allowlist"],
            serde_json::json!([{"channel": "telegram", "sender_id": "@amy"}])
        );

        match prev_home {
            Some(v) => std::env::set_var("DIAS_HOME", v),
            None => std::env::remove_var("DIAS_HOME"),
        }
    }

    /// Plant a fake `$DIAS_HOME` with a known provider secret, point
    /// `DIAS_HOME` at it and rebuild the global shield from it. The
    /// caller holds `SHIELD_ENV_LOCK` and restores via
    /// [`restore_shield_home`] — the same plant/restore pattern as
    /// the approvals shield tests.
    fn plant_shield_home(secret: &str) -> (tempfile::TempDir, Option<String>) {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(
            home.path().join("providers.json"),
            format!(r#"{{"providers":{{"openai":{{"api_key":"{secret}"}}}}}}"#),
        )
        .unwrap();
        let prev_home = std::env::var("DIAS_HOME").ok();
        std::env::set_var("DIAS_HOME", home.path());
        crate::security::refresh_shield();
        assert_eq!(
            crate::security::shield().first_hit(secret),
            Some(crate::security::StoreClass::ProviderKey),
            "fixture shield must track the planted provider key"
        );
        (home, prev_home)
    }

    fn restore_shield_home(prev_home: Option<String>) {
        match prev_home {
            Some(v) => std::env::set_var("DIAS_HOME", v),
            None => std::env::remove_var("DIAS_HOME"),
        }
        crate::security::refresh_shield();
    }

    #[tokio::test]
    async fn tools_run_token_file_read_store_path_is_jailed() {
        // F1 layer 2: even WITH a valid token, file_read through this
        // route cannot reach the store — execution is jailed to the
        // route's own machine workspace
        // ($DIAS_HOME/bots/api_tools_run/machine/workspace), so the
        // store file at the $DIAS_HOME root is refused by the jail
        // and the secret never appears in the response.
        use crate::security::secret_shield::SHIELD_ENV_LOCK;
        let _guard = SHIELD_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        const SECRET: &str = "sk-F1JAILTEST-PROVIDERKEY-77aa10";
        let (home, prev_home) = plant_shield_home(SECRET);
        let store_path = home.path().join("providers.json");
        let bearer = format!("Bearer {TEST_TOKEN}");
        let body = serde_json::json!({
            "tool": "file_read",
            "args": {"path": store_path.to_string_lossy()},
        })
        .to_string();
        let (status, bytes) = call(
            test_router(),
            "POST",
            "/api/tools/run",
            &[("content-type", "application/json"), ("authorization", &bearer)],
            &body,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "tool failure is a 200 contract response");
        let text = String::from_utf8_lossy(&bytes).into_owned();
        assert!(!text.contains(SECRET), "store secret must not leak: {text}");
        let v: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(v["ok"], false, "jailed read must fail as a tool error: {v}");
        restore_shield_home(prev_home);
    }

    #[tokio::test]
    async fn tools_run_token_file_read_workspace_file_is_redacted() {
        // F1 layers 2+3 composed: WITH a valid token, file_read of a
        // file INSIDE the route's jail workspace works — but a known
        // secret planted in that file comes back shield-redacted,
        // never raw, while benign content passes through.
        use crate::security::secret_shield::SHIELD_ENV_LOCK;
        let _guard = SHIELD_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        const SECRET: &str = "sk-F1REDACTTEST-PROVIDERKEY-88bb20";
        let (home, prev_home) = plant_shield_home(SECRET);
        let workspace = home
            .path()
            .join("bots/api_tools_run/machine/workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let note = workspace.join("notes.txt");
        std::fs::write(&note, format!("benign hello\nkey = {SECRET}\n")).unwrap();
        let bearer = format!("Bearer {TEST_TOKEN}");
        let body = serde_json::json!({
            "tool": "file_read",
            "args": {"path": note.to_string_lossy()},
        })
        .to_string();
        let (status, bytes) = call(
            test_router(),
            "POST",
            "/api/tools/run",
            &[("content-type", "application/json"), ("authorization", &bearer)],
            &body,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let text = String::from_utf8_lossy(&bytes).into_owned();
        assert!(!text.contains(SECRET), "planted secret must not leak raw: {text}");
        let v: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(v["ok"], true, "in-workspace read must succeed: {v}");
        let result = v["result"].as_str().unwrap_or_default();
        assert!(result.contains("benign hello"), "benign content passes: {result}");
        assert!(
            result.contains("[REDACTED:provider_key]"),
            "planted secret must be shield-redacted: {result}"
        );
        restore_shield_home(prev_home);
    }

    #[tokio::test]
    async fn tools_run_broker_floor_denies_shell() {
        // (g3) A broker-classified call through the route is
        // EVALUATED, not executed blind: the shell catastrophic floor
        // denies `rm -rf /` immediately (no park, no execution).
        let bearer = format!("Bearer {TEST_TOKEN}");
        let (status, body) = call(
            test_router(),
            "POST",
            "/api/tools/run",
            &[("content-type", "application/json"), ("authorization", &bearer)],
            r#"{"tool": "shell_run", "args": {"cmd": "rm -rf /"}}"#,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let text = String::from_utf8_lossy(&body);
        assert!(
            text.contains("approval broker"),
            "floor denial must surface the broker verdict: {text}"
        );
    }

    #[tokio::test]
    async fn x_dias_token_header_is_accepted() {
        let (status, _) = call(
            test_router(),
            "GET",
            "/api/bots",
            &[evil(), ("x-dias-token", TEST_TOKEN)],
            "",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn wrong_token_gets_401() {
        for bad in ["Bearer wrong-token", "Bearer ", "Basic abc123"] {
            let (status, _) = call(
                test_router(),
                "GET",
                "/api/chat",
                &[evil(), ("authorization", bad)],
                "",
            )
            .await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "header {bad:?} must be rejected");
        }
    }

    #[tokio::test]
    async fn trusted_origin_no_longer_bypasses_token_on_owner_routes() {
        // Global gate (auth-tighten): a trusted Origin is a CORS
        // signal only — on an OWNER route it never substitutes for
        // the token, because a local process (e.g. a bot turn's
        // shell) can stamp any Origin it likes on a raw request.
        for origin in [
            "https://tauri.localhost",
            "tauri://localhost",
            "http://localhost:5173",
            "http://127.0.0.1:18080",
        ] {
            let (status, _) = call(
                test_router(),
                "GET",
                "/api/bots",
                &[("origin", origin)],
                "",
            )
            .await;
            assert_eq!(
                status,
                StatusCode::UNAUTHORIZED,
                "origin {origin} must NOT bypass auth on an owner route"
            );
            // The same origin WITH the token passes.
            let (status, _) = call(
                test_router(),
                "GET",
                "/api/bots",
                &[
                    ("origin", origin),
                    ("authorization", &format!("Bearer {TEST_TOKEN}")),
                ],
                "",
            )
            .await;
            assert_eq!(status, StatusCode::OK, "origin {origin} + token must pass");
        }
        // Exempt probes stay open from any origin (health is not an
        // owner route).
        let (status, _) = call(
            test_router(),
            "GET",
            "/api/health",
            &[("origin", "https://tauri.localhost")],
            "",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn missing_origin_no_longer_bypasses_token_on_owner_routes() {
        // No Origin: the raw curl / bot-shell shape. On an owner
        // route this is exactly the F1 attack posture — 401.
        let (status, _) = call(test_router(), "GET", "/api/bots", &[], "").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        // … while the exempt health probe stays open without one.
        let (status, _) = call(test_router(), "GET", "/api/health", &[], "").await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn owner_routes_require_token_regardless_of_origin() {
        // The F1 attack pattern re-run across route families
        // (auth-tighten attack battery, route level): no-token and
        // forged-trusted-Origin mutations AND sensitive reads all
        // 401; the same calls with the token pass the gate (any
        // non-401 handler verdict).
        let ct = ("content-type", "application/json");
        let forged = ("origin", "http://localhost:5173");
        let cases: &[(&str, &str, &str)] = &[
            ("GET", "/api/bots", ""),
            ("GET", "/api/providers", ""),
            ("POST", "/api/providers/config", r#"{"provider_id":"openai","api_key":"sk-x"}"#),
            ("POST", "/api/chat", r#"{"message":"hi"}"#),
            ("PUT", "/api/bots/b1", r#"{"name":"renamed"}"#),
            ("POST", "/api/bots/b1/crons", r#"{"prompt":"p"}"#),
            ("PATCH", "/api/bots/b1/crons/cron_x", r#"{"paused":true}"#),
            ("DELETE", "/api/bots/b1/crons/cron_x", ""),
            ("POST", "/api/bots/b1/crons/cron_x/test", ""),
            ("POST", "/api/bots/b1/crons/cron_x/rotate-webhook-secret", ""),
            ("GET", "/api/bots/b1/routine-drafts", ""),
            ("DELETE", "/api/bots/b1/routine-drafts/draft_x", ""),
            ("PUT", "/api/mcp/servers", r#"{"servers":{}}"#),
            ("GET", "/api/mcp/servers/export", ""),
            ("POST", "/api/mcp/install", r#"{"name":"x"}"#),
            ("POST", "/api/marketplace/install", r#"{"id":"x"}"#),
            ("POST", "/api/approvals/decide", r#"{"id":"a","decision":"allow"}"#),
            ("GET", "/api/tickets", ""),
            ("POST", "/api/tickets/tkt_x/requeue", "{}"),
            ("POST", "/api/tickets/tkt_x/discard", "{}"),
            ("PUT", "/api/settings/attention", r#"{}"#),
            ("PUT", "/api/settings/initiative", r#"{}"#),
            ("GET", "/api/bots/b1/initiative?session=botmsg_b1", ""),
            ("POST", "/api/bots/b1/initiative/init_x/dismiss", ""),
            ("GET", "/api/admission/decisions", ""),
            ("GET", "/api/sessions", ""),
            ("GET", "/api/browser/logins", ""),
            ("POST", "/api/channels/telegram/webhook/verify-token", r#"{"token":"t"}"#),
            ("POST", "/api/channels/telegram/connect", r#"{"token":"t"}"#),
            ("PUT", "/api/combos", r#"{"combos":[]}"#),
            ("GET", "/api/connectors", ""),
            ("GET", "/api/updates/check", ""),
        ];
        for (method, uri, body) in cases {
            for headers in [&[ct][..], &[ct, forged][..]] {
                let (status, _) = call(test_router(), method, uri, headers, body).await;
                assert_eq!(
                    status,
                    StatusCode::UNAUTHORIZED,
                    "{method} {uri} must 401 without a token (headers: {headers:?})"
                );
            }
            let bearer = format!("Bearer {TEST_TOKEN}");
            let (status, _) = call(
                test_router(),
                method,
                uri,
                &[ct, ("authorization", bearer.as_str())],
                body,
            )
            .await;
            assert_ne!(
                status,
                StatusCode::UNAUTHORIZED,
                "{method} {uri} with a valid token must pass the gate"
            );
        }
        // Wrong token is 401 even from a trusted Origin.
        let (status, _) = call(
            test_router(),
            "GET",
            "/api/bots",
            &[forged, ("authorization", "Bearer nope")],
            "",
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        // Query tokens are honored ONLY on the two header-less GET
        // shapes: here the pages shape passes the gate (handler
        // verdict, not 401); the same query on /api/bots is ignored.
        let (status, _) = call(
            test_router(),
            "GET",
            &format!("/api/pages/some-slug?token={TEST_TOKEN}"),
            &[],
            "",
        )
        .await;
        assert_ne!(status, StatusCode::UNAUTHORIZED, "pages GET accepts ?token=");
        let (status, _) = call(
            test_router(),
            "GET",
            &format!("/api/bots?token={TEST_TOKEN}"),
            &[],
            "",
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "query token ignored off-shape");
    }

    #[tokio::test]
    async fn empty_configured_token_fails_closed() {
        // Fail-closed: a router built with an EMPTY token (broken
        // token store) authorizes nothing — not even a request that
        // presents an empty/absent credential — while exempt probes
        // stay open.
        let router = router_with_token(AppState::with_defaults(), String::new());
        let (status, _) = call(router.clone(), "GET", "/api/bots", &[], "").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, _) = call(
            router.clone(),
            "GET",
            "/api/bots",
            &[("authorization", "Bearer anything")],
            "",
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, _) = call(router, "GET", "/api/health", &[], "").await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn oauth_callback_stays_open() {
        // The user's browser is redirected here by Google; it cannot send a token.
        let (status, _) = call(
            test_router(),
            "GET",
            "/api/connectors/gmail/oauth/callback?code=abc",
            &[evil()],
            "",
        )
        .await;
        assert_ne!(status, StatusCode::UNAUTHORIZED, "OAuth callback must stay open");
    }

    #[tokio::test]
    async fn webhook_ingress_stays_open() {
        let (status, _) = call(
            test_router(),
            "POST",
            "/api/channels/messenger/webhook",
            &[evil(), ("content-type", "application/json")],
            "{}",
        )
        .await;
        assert_ne!(status, StatusCode::UNAUTHORIZED, "webhook ingress must stay open");
    }

    #[tokio::test]
    async fn guarded_routes_still_require_token_with_evil_origin() {
        // Spot-check that the exemption list did not accidentally open real routes.
        for (method, uri) in [
            ("GET", "/api/connectors/gmail/oauth/url"),
            ("GET", "/api/channels/messenger/oauth/start"),
            ("POST", "/api/channels/messenger/oauth/config"),
            ("POST", "/api/chat"),
        ] {
            let (status, _) = call(test_router(), method, uri, &[evil()], "").await;
            assert_eq!(
                status,
                StatusCode::UNAUTHORIZED,
                "{method} {uri} must require auth"
            );
        }
    }

    #[tokio::test]
    async fn cors_preflight_rejects_evil_origin() {
        let req = Request::builder()
            .method("OPTIONS")
            .uri("/api/tools/run")
            .header("origin", "https://evil.com")
            .header("access-control-request-method", "POST")
            .body(Body::empty())
            .unwrap();
        let res = test_router().oneshot(req).await.unwrap();
        assert!(
            res.headers().get("access-control-allow-origin").is_none(),
            "evil origin must not get ACAO"
        );
    }

    #[tokio::test]
    async fn cors_preflight_allows_tauri_origin() {
        let req = Request::builder()
            .method("OPTIONS")
            .uri("/api/tools/run")
            .header("origin", "https://tauri.localhost")
            .header("access-control-request-method", "POST")
            .header("access-control-request-headers", "content-type,x-dias-token")
            .body(Body::empty())
            .unwrap();
        let res = test_router().oneshot(req).await.unwrap();
        assert_eq!(
            res.headers().get("access-control-allow-origin").map(|v| v.to_str().unwrap()),
            Some("https://tauri.localhost"),
        );
        // x-dias-token must survive preflight so browser clients can send it.
        let allow_headers = res
            .headers()
            .get("access-control-allow-headers")
            .map(|v| v.to_str().unwrap().to_ascii_lowercase())
            .unwrap_or_default();
        assert!(
            allow_headers.contains("x-dias-token"),
            "preflight must allow x-dias-token, got: {allow_headers}"
        );
    }

    #[tokio::test]
    async fn cors_preflight_allows_patch_for_cron_route() {
        // Wave 3 added the API's first PATCH route (cron job update) and the
        // desktop's first PATCH fetch (pause/resume + drill-in save). A PATCH
        // with Authorization + JSON content-type is not a CORS simple
        // request, so without PATCH in allow_methods the webview preflight
        // blocks the call before it ever reaches the router.
        let req = Request::builder()
            .method("OPTIONS")
            .uri("/api/bots/b1/crons/j1")
            .header("origin", "https://tauri.localhost")
            .header("access-control-request-method", "PATCH")
            .header("access-control-request-headers", "content-type,authorization")
            .body(Body::empty())
            .unwrap();
        let res = test_router().oneshot(req).await.unwrap();
        assert_eq!(
            res.headers().get("access-control-allow-origin").map(|v| v.to_str().unwrap()),
            Some("https://tauri.localhost"),
        );
        let allow_methods = res
            .headers()
            .get("access-control-allow-methods")
            .map(|v| v.to_str().unwrap().to_ascii_uppercase())
            .unwrap_or_default();
        assert!(
            allow_methods.contains("PATCH"),
            "preflight must allow PATCH, got: {allow_methods}"
        );
    }

    // --- Turn status (GET /api/turns/status) --------------------------------

    /// The status endpoint reflects the SAME TurnLocks the chat/group
    /// routes acquire: holding a `chat:` / `group:` guard makes the
    /// matching query answer `running: true`; releasing it (or asking
    /// about an unknown conversation) answers `false`. On the pre-fix
    /// tree this route does not exist (404), so this test fails there.
    #[tokio::test]
    async fn turn_status_reflects_held_and_released_locks() {
        // Literal lock keys (not the key helpers) so this test also
        // compiles — and fails on the 404 — against the pre-fix tree.
        let state = AppState::with_defaults();
        // Hold a DM-session lock and a group lock on the shared state.
        let dm_guard = state
            .turn
            .try_acquire("chat:sess-status-dm")
            .expect("dm lock acquires");
        let group_guard = state
            .turn
            .try_acquire("group:grp-status-1")
            .expect("group lock acquires");
        let bearer = format!("Bearer {TEST_TOKEN}");
        let get_status = |uri: &str| {
            let router = router_with_token(state.clone(), TEST_TOKEN.to_string());
            let bearer = bearer.clone();
            let uri = uri.to_string();
            async move {
                let (status, body) = call(
                    router,
                    "GET",
                    &uri,
                    &[("origin", "https://evil.com"), ("authorization", &bearer)],
                    "",
                )
                .await;
                assert_eq!(status, StatusCode::OK, "GET status must answer 200");
                serde_json::from_slice::<Value>(&body).unwrap()
            }
        };
        // Held locks read as running, per conversation kind.
        let v = get_status("/api/turns/status?session_id=sess-status-dm").await;
        assert_eq!(v["running"], serde_json::json!(true), "dm held: {v}");
        let v = get_status("/api/turns/status?group_id=grp-status-1").await;
        assert_eq!(v["running"], serde_json::json!(true), "group held: {v}");
        // A bot_id query naming the DM's bot does not confuse the
        // session answer; the session key is what the chat route holds.
        let v = get_status("/api/turns/status?bot_id=some-bot").await;
        assert_eq!(v["running"], serde_json::json!(false), "bot idle: {v}");
        // Unknown conversations are never running.
        let v = get_status("/api/turns/status?session_id=nope&group_id=nope").await;
        assert_eq!(v["running"], serde_json::json!(false), "unknown: {v}");
        let v = get_status("/api/turns/status").await;
        assert_eq!(v["running"], serde_json::json!(false), "no ids: {v}");
        // Releasing a lock flips its answer back to not-running.
        drop(dm_guard);
        let v = get_status("/api/turns/status?session_id=sess-status-dm").await;
        assert_eq!(v["running"], serde_json::json!(false), "dm released: {v}");
        // The group lock is unaffected by the DM release.
        let v = get_status("/api/turns/status?group_id=grp-status-1").await;
        assert_eq!(v["running"], serde_json::json!(true), "group still held: {v}");
        drop(group_guard);
        let v = get_status("/api/turns/status?group_id=grp-status-1").await;
        assert_eq!(v["running"], serde_json::json!(false), "group released: {v}");
    }

    async fn extract_json(
        content_type: Option<&str>,
        body: &str,
    ) -> Result<Map<String, Value>, ApiError> {
        let mut builder = Request::builder().method("POST").uri("/api/x");
        if let Some(ct) = content_type {
            builder = builder.header("content-type", ct);
        }
        let req: axum::extract::Request = builder.body(Body::from(body.to_string())).unwrap();
        JsonBody::from_request(req, &()).await.map(|j| j.0)
    }

    #[tokio::test]
    async fn json_body_rejects_non_json_content_type() {
        let err = extract_json(Some("text/plain"), r#"{"a":1}"#).await.unwrap_err();
        assert_eq!(err.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }

    #[tokio::test]
    async fn json_body_rejects_missing_content_type_with_body() {
        // fetch(mode:"no-cors") downgrades application/json to text/plain or
        // drops it — a typeless non-empty body must not be parsed as JSON.
        let err = extract_json(None, r#"{"a":1}"#).await.unwrap_err();
        assert_eq!(err.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }

    #[tokio::test]
    async fn json_body_allows_typeless_empty_body() {
        // Existing clients POST with no body and no Content-Type (e.g.
        // channel disconnect); that must keep returning {}.
        let map = extract_json(None, "").await.unwrap();
        assert!(map.is_empty());
        let map = extract_json(None, "  \n ").await.unwrap();
        assert!(map.is_empty());
    }

    #[tokio::test]
    async fn json_body_allows_json_with_parameters() {
        let map = extract_json(Some("application/json; charset=utf-8"), r#"{"a":1}"#)
            .await
            .unwrap();
        assert_eq!(map["a"], serde_json::json!(1));
        let map = extract_json(Some("Application/JSON"), r#"{"b":2}"#).await.unwrap();
        assert_eq!(map["b"], serde_json::json!(2));
    }

    #[tokio::test]
    async fn json_body_keeps_python_error_shapes() {
        let err = extract_json(Some("application/json"), "not json").await.unwrap_err();
        assert_eq!(err.status(), StatusCode::BAD_REQUEST);
        let err = extract_json(Some("application/json"), "[1,2]").await.unwrap_err();
        assert_eq!(err.status(), StatusCode::BAD_REQUEST);
    }
}
