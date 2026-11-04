//! Event-triggered routines: the firing side of `CronTrigger` jobs
//! (see `crate::tools::cron` for the data model).
//!
//! Two trigger sources:
//!
//! * **Channel messages** — [`on_channel_message`] is called from the
//!   ONE channel ingress funnel (`channel_runner::handle_message`:
//!   every channel family — legacy pollers, the messenger / whatsapp
//!   / line / zalo / feishu webhook-receive routes, and the BBP
//!   bridges — converges there via `process_channel`). Matching jobs
//!   fire through the shared cron fire path
//!   ([`super::cron::fire_event`]).
//! * **Webhooks** — [`webhook_receive`] serves
//!   `POST /api/routines/webhook/{token}` (auth-exempt at the API
//!   token layer; the per-job secret is the credential).
//!
//! Both sources pass the per-job rate guard first: at most one fire
//! per [`TRIGGER_MIN_INTERVAL_SECS`] and at most
//! [`TRIGGER_MAX_PER_HOUR`] fires per rolling hour. Excess fires are
//! DROPPED (never queued) and logged. The guard is in-memory only —
//! it resets on restart, which is acceptable for v1 (the limits are
//! anti-spam guardrails, not billing counters).
//!
//! [`TRIGGER_MIN_INTERVAL_SECS`]: crate::tools::cron::TRIGGER_MIN_INTERVAL_SECS
//! [`TRIGGER_MAX_PER_HOUR`]: crate::tools::cron::TRIGGER_MAX_PER_HOUR

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, OnceLock};

use axum::{
    body::Body,
    extract::{Path, State},
    http::{header, HeaderMap, Request, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::state::{boom_home_dir, now_epoch, AppState, InboundMessage};
use crate::tools::cron::{
    self as cron_tools, CronTrigger, TRIGGER_MAX_PER_HOUR, TRIGGER_MIN_INTERVAL_SECS,
};

/// Webhook request bodies are capped at 64 KiB; larger → 413.
pub const WEBHOOK_MAX_BODY_BYTES: usize = 64 * 1024;
const HOUR_SECS: i64 = 3600;

// ---------------------------------------------------------------------------
// Rate guard
// ---------------------------------------------------------------------------

/// In-memory per-job fire-window guard: min interval between fires
/// AND a rolling-hour cap. `try_record` returns false when the fire
/// must be dropped; a dropped fire is NOT recorded (it must not push
/// the window forward and starve later legitimate fires).
#[derive(Default)]
pub struct RateGuard {
    windows: Mutex<HashMap<String, VecDeque<i64>>>,
}

impl RateGuard {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn try_record(&self, job_id: &str, now: i64) -> bool {
        let mut map = self
            .windows
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let window = map.entry(job_id.to_string()).or_default();
        while let Some(&front) = window.front() {
            if now - front >= HOUR_SECS {
                window.pop_front();
            } else {
                break;
            }
        }
        if let Some(&last) = window.back() {
            if now - last < TRIGGER_MIN_INTERVAL_SECS {
                return false;
            }
        }
        if window.len() >= TRIGGER_MAX_PER_HOUR {
            return false;
        }
        window.push_back(now);
        true
    }

    /// Drop a job's window entirely (the job was deleted — its
    /// rate state must not linger or leak into a future job).
    pub fn forget(&self, job_id: &str) {
        let mut map = self
            .windows
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        map.remove(job_id);
    }
}

/// Forget the global guard's state for a deleted job (called by
/// the DELETE cron route).
pub fn forget_rate_state(job_id: &str) {
    global_guard().forget(job_id);
}

fn global_guard() -> &'static RateGuard {
    static GUARD: OnceLock<RateGuard> = OnceLock::new();
    GUARD.get_or_init(RateGuard::new)
}

// ---------------------------------------------------------------------------
// Webhook credentials
// ---------------------------------------------------------------------------

/// sha256 hex of `data` — the stored form of a webhook secret.
pub fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push(char::from_digit((b >> 4) as u32, 16).unwrap_or('0'));
        out.push(char::from_digit((b & 0xf) as u32, 16).unwrap_or('0'));
    }
    out
}

/// Generate `(token, secret_plaintext, secret_hash)` for a new
/// webhook routine. Randomness comes from the same CSPRNG source as
/// the per-install API token (`auth::generate_token`, getrandom):
/// the token is 32 hex chars, the secret 64 hex chars.
pub fn generate_webhook_credentials() -> Result<(String, String, String), String> {
    let token_full = super::auth::generate_token()?;
    let secret = super::auth::generate_token()?;
    let token = token_full[..32].to_string();
    let hash = sha256_hex(secret.as_bytes());
    Ok((token, secret, hash))
}

// ---------------------------------------------------------------------------
// Channel matcher
// ---------------------------------------------------------------------------

/// Pure match of one channel trigger against a normalized inbound
/// message. Every set filter must pass: channel exact, `chat_id`
/// exact when set, `sender` exact when set, `keyword` a
/// case-insensitive substring of the text when set. Bot-originated
/// messages are excluded unless the trigger opts in
/// (`allow_bot_messages`). Webhook triggers never match here.
pub fn trigger_matches(
    trigger: &CronTrigger,
    channel: &str,
    chat_id: &str,
    sender: Option<&str>,
    text: &str,
    bot_originated: bool,
) -> bool {
    let CronTrigger::ChannelMessage {
        channel: want_channel,
        chat_id: want_chat,
        sender: want_sender,
        keyword,
        allow_bot_messages,
    } = trigger
    else {
        return false;
    };
    if bot_originated && !allow_bot_messages {
        return false;
    }
    if want_channel != channel {
        return false;
    }
    if let Some(want) = want_chat {
        if want != chat_id {
            return false;
        }
    }
    if let Some(want) = want_sender {
        if sender != Some(want.as_str()) {
            return false;
        }
    }
    if let Some(kw) = keyword {
        if !text.to_lowercase().contains(&kw.to_lowercase()) {
            return false;
        }
    }
    true
}

/// Cut `text` to at most `max` chars (trigger context blocks).
fn truncate_chars(text: &str, max: usize) -> String {
    let mut out: String = text.chars().take(max).collect();
    if text.chars().count() > max {
        out.push('…');
    }
    out
}

/// The channel ingress hook: called by `channel_runner::handle_message`
/// AFTER the existing own-post (self-echo) drop has been evaluated —
/// `bot_originated` carries that verdict (plus the bridge/Discord
/// pre-filters documented in the runner). Every enabled
/// channel-triggered job whose filters match fires, spawned so
/// ingress is never blocked. Jobs whose bot no longer exists are
/// skipped silently (there is nothing to fire and nothing to record
/// on that is worth spamming the log for on every message).
pub fn on_channel_message(
    state: &AppState,
    channel: &str,
    msg: &InboundMessage,
    bot_originated: bool,
) {
    let jobs = cron_tools::list_jobs_at(&boom_home_dir(), None);
    for job in jobs {
        // Wave 3: a paused routine is skipped here — BEFORE the
        // admission evaluator and BEFORE the rate guard — so a
        // paused routine creates no ticket and consumes no rate
        // budget (same ordering as disabled).
        if !job.enabled || job.paused {
            continue;
        }
        let Some(trigger) = &job.trigger else {
            continue;
        };
        // IDEA 2: the matcher runs with the bot-origin rule
        // NEUTRALIZED (bot_originated=false) — every other filter
        // (channel/chat/sender/keyword) applies exactly as before,
        // and the bot-origin decision itself is made by the ONE
        // admission evaluator below (bot + no opt-in → Ignore
        // `bot_sender`; bot + opt-in → the opt-in path). Outcomes
        // are identical to the old in-matcher exclusion; what
        // changes is that the exclusion is now audited like every
        // other admission decision. `trigger_matches` keeps its
        // bot rule for its other callers/tests.
        if !trigger_matches(
            trigger,
            channel,
            &msg.chat_id,
            msg.sender.as_deref(),
            &msg.text,
            false,
        ) {
            continue;
        }
        let Some(bot) = state.storage.get_bot(&job.bot_id) else {
            continue;
        };
        // IDEA 2 admission (DESIGN §5): matcher → admission →
        // rate guard → fire. Observed/ignored events never consume
        // rate budget; admitted fires keep the guard exactly.
        {
            use super::admission::{
                evaluate, make_record, record_decision, AdmissionInput, AdmissionSource,
                Decision, SenderKind,
            };
            let (exact_sender, allow_bot) = match trigger {
                CronTrigger::ChannelMessage {
                    sender,
                    allow_bot_messages,
                    ..
                } => (sender.as_deref(), *allow_bot_messages),
                CronTrigger::Webhook { .. } => unreachable!("matcher only matches channel"),
            };
            // The channel-binding list guards the binding's own bot
            // only (DESIGN §2).
            let binding = state.channels.binding(channel);
            let chan_list: &[super::admission::AllowedSender] =
                if binding.bot_id.as_deref() == Some(job.bot_id.as_str()) {
                    &binding.sender_allowlist
                } else {
                    &[]
                };
            // IDEA 2 review F3: `bot_originated` (self-echo) OR an
            // adapter-flagged bot author (Telegram `from.is_bot`,
            // Discord `author.bot` on the message) both classify as
            // Bot — the ceiling then applies to third-party bots
            // too, with the `allow_bot_messages` opt-in as the only
            // way through, exactly as for self-echo.
            let sender_kind = if bot_originated || msg.sender_is_bot {
                SenderKind::Bot
            } else if msg.sender.is_some() {
                SenderKind::Human
            } else {
                SenderKind::Unknown
            };
            let v = evaluate(&AdmissionInput {
                source: AdmissionSource::RoutineChannel,
                channel,
                sender: msg.sender.as_deref(),
                sender_kind,
                accept_mode: job.accept_mode,
                bot_allowlist: &bot.sender_allowlist,
                channel_allowlist: chan_list,
                exact_sender_filter: exact_sender,
                allow_bot_messages: allow_bot,
            });
            // Every verdict is audited, stamped with the
            // deterministic ticket id the fire would create (and,
            // when admitted, the id it DOES create below).
            record_decision(&make_record(
                AdmissionSource::RoutineChannel,
                &job.bot_id,
                channel,
                Some(&msg.chat_id),
                msg.sender.as_deref(),
                sender_kind,
                &v,
                Some(&job.id),
                super::tickets::routine_channel_ticket_id(&job.id, channel, &msg.id),
            ));
            if v.decision != Decision::Admit {
                state.api_log(format!(
                    "routine trigger: job {} {} by admission ({})",
                    job.id,
                    v.decision.as_str(),
                    v.reason
                ));
                continue;
            }
        }
        if !global_guard().try_record(&job.id, now_epoch()) {
            state.api_log(format!(
                "routine trigger: job {} dropped — rate limit \
                 (min {TRIGGER_MIN_INTERVAL_SECS}s between fires, \
                 max {TRIGGER_MAX_PER_HOUR}/hour)",
                job.id
            ));
            continue;
        }
        state.api_log(format!(
            "routine trigger: job {} fired by channel_message:{channel}",
            job.id
        ));
        let sender = msg.sender.as_deref().unwrap_or("unknown");
        let prompt = format!(
            "{}\n\n[Triggered by a {channel} message from {sender} in chat {}]\n{}",
            job.prompt,
            msg.chat_id,
            truncate_chars(&msg.text, 2000),
        );
        // Ticket keying (N2): this hook runs from
        // `handle_message` AFTER the channel gate (self-echo
        // branch with `bot_originated = true`, proceed path with
        // `false`). Nothing on this side dedupes by message id:
        // the matcher never consults `msg.id`, the gate's
        // seen-set claim is skipped for empty ids (F7a) while its
        // self-echo / pause checks stay unconditional, and the
        // RateGuard above is time-based — so an id-less trigger
        // reaches here once per arrival, and the ticket key was
        // the only place it could collapse. `NewTicket::
        // routine_channel` keys an empty id with a per-arrival
        // nonce, so two id-less triggers mint two tickets.
        let ticket = super::tickets::NewTicket::routine_channel(
            &job.bot_id,
            &job.id,
            channel,
            &msg.id,
            format!("channel_message:{channel}"),
            prompt.clone(),
        );
        let state = state.clone();
        let source = format!("channel_message:{channel}");
        tokio::spawn(async move {
            super::cron::fire_event(&state, &job, prompt, source, ticket).await;
        });
    }
}

// ---------------------------------------------------------------------------
// Webhook endpoint
// ---------------------------------------------------------------------------

fn not_found() -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(json!({ "error": "not found" })),
    )
        .into_response()
}

/// `POST /api/routines/webhook/{token}` — fire one webhook-triggered
/// routine. The presented secret (`X-Boom-Webhook-Secret` header, or
/// `Authorization: Bearer <secret>`) is sha256-hashed and compared
/// in constant time against the stored hash. EVERY failure — unknown
/// token, disabled job, missing/wrong secret — answers the same 404
/// so the endpoint is no oracle for which tokens exist.
pub async fn webhook_receive(
    State(state): State<AppState>,
    Path(token): Path<String>,
    headers: HeaderMap,
    req: Request<Body>,
) -> Response {
    let bytes = match axum::body::to_bytes(req.into_body(), WEBHOOK_MAX_BODY_BYTES + 1).await {
        Ok(b) if b.len() <= WEBHOOK_MAX_BODY_BYTES => b,
        Ok(_) => {
            return (
                StatusCode::PAYLOAD_TOO_LARGE,
                Json(json!({ "error": "request body too large" })),
            )
                .into_response()
        }
        // to_bytes errors when the body exceeds the read limit.
        Err(_) => {
            return (
                StatusCode::PAYLOAD_TOO_LARGE,
                Json(json!({ "error": "request body too large" })),
            )
                .into_response()
        }
    };
    let jobs = cron_tools::list_jobs_at(&boom_home_dir(), None);
    let job = jobs.into_iter().find(|j| {
        matches!(
            &j.trigger,
            Some(CronTrigger::Webhook { token: t, .. }) if t == &token
        )
    });
    // Wave 3: a PAUSED job answers the same uniform 404 as a
    // disabled/unknown one (no existence leak), but the drop is
    // logged so the owner can see why deliveries stopped. The paused
    // check itself sits after the secret comparison below, so a
    // caller who knows only the token (it travels in URLs) cannot
    // spam the owner's log. Disabled jobs keep the silent behavior.
    let Some(job) = job.filter(|j| j.enabled) else {
        return not_found();
    };
    let Some(CronTrigger::Webhook { secret_hash, .. }) = &job.trigger else {
        return not_found();
    };
    let presented = headers
        .get("x-boom-webhook-secret")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
        .or_else(|| {
            headers
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| {
                    let (scheme, rest) = v.split_once(char::is_whitespace)?;
                    if scheme.eq_ignore_ascii_case("bearer") {
                        Some(rest.trim().to_string())
                    } else {
                        None
                    }
                })
        });
    let Some(presented) = presented.filter(|s| !s.is_empty()) else {
        return not_found();
    };
    let presented_hash = sha256_hex(presented.as_bytes());
    if !super::auth::constant_time_eq(presented_hash.as_bytes(), secret_hash.as_bytes()) {
        return not_found();
    }
    // Paused drop (see the note at the enabled filter above): the
    // secret is proven, so logging this drop cannot be spammed by
    // token-only callers.
    if job.paused {
        state.api_log(format!(
            "routine trigger: job {} webhook dropped — routine is paused",
            job.id
        ));
        return not_found();
    }
    // Deterministic ticket key (IDEA 1): the caller's idempotency
    // header when present, else a hash of the raw body — a retried
    // delivery of the same webhook intakes the same ticket.
    // (Computed before admission: the audit record stamps it.)
    let header_pairs: Vec<(String, Option<String>)> = headers
        .iter()
        .map(|(k, v)| (k.as_str().to_string(), v.to_str().ok().map(str::to_string)))
        .collect();
    let delivery_key = super::tickets::webhook_delivery_key(
        header_pairs
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_deref())),
        &bytes,
    );
    // IDEA 2 admission (DESIGN §5): secret → admission → rate
    // guard → fire. Admission never replaces the secret check or
    // the guard; it sits before the guard only so observed/ignored
    // deliveries don't burn fire budget. Webhooks have no
    // extractable sender — the sender of record is the
    // authenticated delivery source (`webhook:<token>`, kind
    // `system`) and allowlists do not apply (DESIGN §3).
    {
        use super::admission::{
            evaluate, make_record, record_decision, AdmissionInput, AdmissionSource, Decision,
            SenderKind,
        };
        let sender_label = format!("webhook:{token}");
        let v = evaluate(&AdmissionInput {
            source: AdmissionSource::RoutineWebhook,
            channel: "webhook",
            sender: Some(&sender_label),
            sender_kind: SenderKind::System,
            accept_mode: job.accept_mode,
            bot_allowlist: &[],
            channel_allowlist: &[],
            exact_sender_filter: None,
            allow_bot_messages: false,
        });
        record_decision(&make_record(
            AdmissionSource::RoutineWebhook,
            &job.bot_id,
            "webhook",
            None,
            Some(&sender_label),
            SenderKind::System,
            &v,
            Some(&job.id),
            super::tickets::routine_webhook_ticket_id(&job.id, &delivery_key),
        ));
        if v.decision != Decision::Admit {
            state.api_log(format!(
                "routine trigger: job {} {} by admission ({})",
                job.id,
                v.decision.as_str(),
                v.reason
            ));
            // Ack: the delivery was authentic; observe/off is the
            // owner's choice, not an error — no retry storm, and
            // the same response shape as a fire.
            return (
                StatusCode::ACCEPTED,
                Json(json!({ "ok": true, "admission": v.decision.as_str() })),
            )
                .into_response();
        }
    }
    if !global_guard().try_record(&job.id, now_epoch()) {
        state.api_log(format!(
            "routine trigger: job {} webhook fire dropped — rate limit \
             (min {TRIGGER_MIN_INTERVAL_SECS}s between fires, \
             max {TRIGGER_MAX_PER_HOUR}/hour)",
            job.id
        ));
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({ "error": "rate limit exceeded" })),
        )
            .into_response();
    }
    state.api_log(format!(
        "routine trigger: job {} fired by webhook",
        job.id
    ));
    let payload = match serde_json::from_slice::<Value>(&bytes) {
        Ok(v) => serde_json::to_string_pretty(&v).unwrap_or_else(|_| "{}".to_string()),
        Err(_) => String::from_utf8_lossy(&bytes).into_owned(),
    };
    let prompt = format!(
        "{}\n\n[Triggered by webhook]\n{}",
        job.prompt,
        truncate_chars(&payload, 4000),
    );
    let ticket = super::tickets::NewTicket::routine_webhook(
        &job.bot_id,
        &job.id,
        &delivery_key,
        prompt.clone(),
    );
    let state_clone = state.clone();
    tokio::spawn(async move {
        super::cron::fire_event(&state_clone, &job, prompt, "webhook".to_string(), ticket).await;
    });
    (StatusCode::ACCEPTED, Json(json!({ "ok": true }))).into_response()
}

#[cfg(test)]
#[path = "routine_triggers_tests.rs"]
mod routine_triggers_tests;
