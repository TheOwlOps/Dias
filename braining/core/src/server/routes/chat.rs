//! `POST /api/chat` — one agent turn, JSON or SSE.
//!
//! Request body: `{prompt, strategy?, session_id?, bot_id?, app_hint?}`.
//! Response (JSON): `{reply, session_id, strategy, errors}` — the exact shape
//! the frontend's `parseChatReply` requires. Since the TurnPool
//! (parallel-chat P1) the reply also carries `turn_id`, `seq` and
//! `reply_to` (the turn this reply answers — the same id), and the
//! SSE `status`/`message`/`done` events carry them too; older
//! clients ignore the new fields. The returned `session_id` is
//! the conversation's canonical id: a plain client id combined with a
//! `bot_id` is scoped per bot (`botchat_<bot_id>_<id>`, see
//! [`scoped_session_id`]) so two bots can never share one history.
//! Response (SSE, when `Accept` contains `text/event-stream`): events
//! `status {phase:"thinking"}` → `message {text}` → `done {session_id, strategy, errors}`,
//! or `error {error: "chat turn failed"}`.
//!
//! When no LLM provider is configured (nothing saved via
//! `POST /api/providers/config` yet) the route answers 503
//! [`NOT_CONFIGURED_MESSAGE`] — before the turn lock and before the SSE
//! branch — instead of running a turn.


use axum::{
    extract::State,
    http::{header, HeaderMap},
    response::{sse::Event, IntoResponse, Response, Sse},
    Json,
};
use serde_json::{json, Value};

use super::super::{
    state::{now_epoch, AppState, BotTools, TurnRequest, TurnResult},
    ApiError, JsonBody,
};
use crate::groups::bot_factory::BOT_FACTORY_CONTEXT;
use crate::groups::sanitize_group_text;
use crate::tools::retrieval::{RetrievalCollector, RETRIEVAL_CONTEXT};
use crate::server::{TurnError, CHAT_STRATEGIES};

mod context;
mod events;
#[cfg(test)]
mod tests;

pub(crate) use context::*;
pub(crate) use events::{friendly_llm_turn_error, friendly_turn_error};
use events::{phase_payload, sse_event};

/// The single 503 message used both by the pre-turn `is_configured()`
/// check and by the `TurnError::NotConfigured` mapping below: the chat
/// brain has no LLM provider to call. Save one via
/// `POST /api/providers/config` first.
pub(crate) const NOT_CONFIGURED_MESSAGE: &str = "no LLM provider configured";

/// Clean a 1:1 (DM) bot reply before it is persisted or shown.
///
/// Group replies already pass through [`sanitize_group_text`] at
/// `persist_reply` (bot_groups.rs), but DM replies historically did
/// not — a bot that pasted a raw tool/"research pack" JSON dump into
/// its answer leaked the whole dump into the user's 1:1 thread. This
/// is the single cleaning step for this route: both response paths
/// below (plain JSON and SSE) run the reply through it BEFORE the
/// text is persisted via `append_session_message` and before it is
/// emitted to the client, so live view and history agree.
pub(crate) fn clean_dm_reply(reply: &str) -> String {
    sanitize_group_text(reply)
}

/// End-of-turn plan settle, shared by both completion paths below
/// (plain JSON and SSE), per-turn since the TurnPool (parallel-chat
/// §2.2): a finishing turn settles ONLY the plan steps it owns
/// (stamped with its `turn_id` at publish time — see
/// `tools::plan::settle_plan_for_turn`). Steps of a sibling turn
/// still flying are left alone. Fallback for steps with no owner
/// (published before the pool existed): they are settled only by
/// the LAST turn flying for the conversation — while siblings fly,
/// the last one will settle them. Best-effort by contract — a
/// settle failure never fails the turn that triggered it.
fn settle_session_plan(
    pool: &std::sync::Arc<crate::server::turn_pool::TurnPool>,
    turn_key: &str,
    session_id: &str,
    turn_id: &str,
) {
    // This turn still holds its permit at settle time, so a count
    // of 1 means no sibling is flying.
    let settle_unowned = pool.running_count(turn_key) <= 1;
    crate::tools::plan::settle_plan_for_turn(session_id, turn_id, settle_unowned);
}

/// The storage session id for one `/api/chat` conversation
/// (session scoping — cross-bot isolation): history is keyed by
/// session id alone in the storage layer, so a PLAIN client
/// session id shared by two bots would merge both bots' turns
/// into one shared history — each bot would be injected the other
/// bot's private turns (the cap 18-bot-dm harness defect). Plain
/// ids are therefore scoped per bot as `botchat_<bot_id>_<id>`:
///
/// - no bot (bot-less chat) → the id is unchanged: bot-less chat
///   keeps its own namespace and behaviour;
/// - `botmsg_…` ids are already namespaced by their owning bot
///   (the desktop's `botmsg_<bot_id>` sessions — validated by
///   [`validate_chat_session`]) → unchanged;
/// - an already-scoped id for THIS bot → unchanged, so a client
///   echoing the `session_id` a previous response returned does
///   not get double-scoped;
/// - any other id with a bot → `botchat_<bot_id>_<id>`.
pub(crate) fn scoped_session_id(session_id: &str, bot_id: Option<&str>) -> String {
    let Some(bot_id) = bot_id.filter(|b| !b.is_empty()) else {
        return session_id.to_string();
    };
    if session_id.starts_with("botmsg_")
        || session_id.starts_with(&format!("botchat_{bot_id}_"))
    {
        return session_id.to_string();
    }
    format!("botchat_{bot_id}_{session_id}")
}

/// Legacy-history claim for a freshly scoped session (Amendment
/// A — dual-read/migration, NO clean break): histories written
/// before session scoping live under the plain client id. The
/// first bot to run a turn on that id claims them — history,
/// plan, saved images and the auto-compact watermark move to the
/// scoped id — so the conversation continues seamlessly for its
/// owner, while any OTHER bot asking for the same plain id from
/// then on starts with its own empty history instead of reading
/// (a copy of) the claimed one. The history move itself is
/// atomic in the storage layer
/// ([`claim_session_messages`](crate::server::state::Storage::claim_session_messages)),
/// so two bots racing their first turns cannot both win it.
/// Called only when `scoped != client` (a plain id with a bot).
/// Best-effort throughout: a failed move leaves the legacy
/// history readable under the plain id for a later retry.
fn claim_legacy_session(state: &AppState, client_session_id: &str, scoped_session_id: &str) {
    if !state
        .storage
        .claim_session_messages(client_session_id, scoped_session_id)
    {
        return;
    }
    // The history moved — the session's other per-session state
    // follows it, under the same claim semantics.
    crate::tools::plan::move_plan(client_session_id, scoped_session_id);
    let images = crate::server::attachments::load_session_images(client_session_id);
    if !images.is_empty() {
        crate::server::attachments::save_session_images(scoped_session_id, &images);
        crate::server::attachments::delete_session_images(client_session_id);
    }
    if let Some(watermark) = state.storage.compact_watermark(client_session_id) {
        let _ = state.storage.set_compact_watermark(scoped_session_id, watermark);
    }
}

/// Validate a client-supplied `session_id` for `/api/chat` (A2-W3-02).
///
/// Server-owned session namespaces must not be addressable through this
/// route with a mismatched (or missing) bot:
///
/// - `botmsg_…` sessions belong to the bot-message route. They are only
///   accepted here when `bot_id` names the exact owning bot — i.e. the
///   session is `botmsg_<bot_id>` or a variant `botmsg_<bot_id>_…` of it
///   (mirrors the guard in `bots.rs`). This rejects other bots' 1:1
///   sessions (`botmsg_<other>`), group-DM sessions
///   (`botmsg_<group_id>_<bot_id>`) and global-DM sessions
///   (`botmsg_dm_<bot_id>`), none of which belong to `/api/chat`.
/// - `botchat_…` sessions are the scoped form this route itself
///   mints for plain ids (see [`scoped_session_id`]). They are
///   only accepted when `bot_id` names the exact bot embedded in
///   the id (`botchat_<bot_id>_…`); a bot-less turn, or another
///   bot, may not address one directly.
/// - `cron_…` sessions are server-owned cron sessions, `chan_…`
///   and `chan:…` (BBP routing-string) sessions belong to channel
///   conversations (channel_runner), and
///   `compact_…` / `memextract_…` are server-derived scratch sessions
///   (misc routes). None of them are ever addressable via `/api/chat`.
/// - Anything else (plain client session ids such as `session_…` or
///   client-generated ids) is allowed unchanged — the desktop client
///   uses its own ids.
fn validate_chat_session(session_id: &str, bot_id: Option<&str>) -> Result<(), ApiError> {
    // Every rejection carries the same machine-readable code so the
    // desktop can map it to localized copy; the human message stays
    // byte-identical to what the guard has always returned.
    if session_id.starts_with("botmsg_") {
        let own = bot_id.filter(|b| !b.is_empty()).is_some_and(|b| {
            session_id == format!("botmsg_{b}")
                || session_id.starts_with(&format!("botmsg_{b}_"))
        });
        if !own {
            return Err(ApiError::bad_request(
                "session_id must belong to this bot",
            )
            .with_code("session_bot_mismatch"));
        }
    } else if session_id.starts_with("botchat_") {
        let own = bot_id.filter(|b| !b.is_empty()).is_some_and(|b| {
            session_id.starts_with(&format!("botchat_{b}_"))
        });
        if !own {
            return Err(ApiError::bad_request(
                "session_id must belong to this bot",
            )
            .with_code("session_bot_mismatch"));
        }
    } else if ["cron_", "chan_", "chan:", "compact_", "memextract_"]
        .iter()
        .any(|prefix| session_id.starts_with(prefix))
    {
        return Err(ApiError::bad_request(
            "session_id must belong to this bot",
        )
        .with_code("session_bot_mismatch"));
    }
    Ok(())
}

pub async fn chat(
    State(state): State<AppState>,
    headers: HeaderMap,
    JsonBody(body): JsonBody,
) -> Result<Response, ApiError> {
    // -- validate ---------------------------------------------------------
    // The prompt may be empty when the turn carries new images
    // (checked below, once images are parsed).
    let prompt = match body.get("prompt") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(p)) => p.to_string(),
        Some(_) => return Err(ApiError::bad_request("prompt must be a string")),
    };
    let strategy = body
        .get("strategy")
        .and_then(|v| v.as_str())
        .unwrap_or("auto");
    if !CHAT_STRATEGIES.contains(&strategy) {
        return Err(ApiError::bad_request(format!(
            "strategy must be one of: {}",
            CHAT_STRATEGIES.join(", ")
        )));
    }
    let strategy = strategy.to_string();
    let client_session_id = match body.get("session_id").and_then(|v| v.as_str()) {
        Some(s) if !s.is_empty() => s.to_string(),
        _ => format!("session_{}", now_epoch()),
    };
    // No composer mode any more: routing is automatic (the harness
    // reads the prompt — chitchat fast path, everything else the
    // agent loop). A client-sent "mode" is ignored.
    let mode: Option<String> = None;
    let bot_id: Option<String> = match body.get("bot_id") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => return Err(ApiError::bad_request("bot_id must be a string")),
    };
    // App focus: the composer's `@` pick of a connected app for this
    // one turn. Steering only — it never widens or narrows the bot's
    // tool scope, it tells the model which connected app the owner
    // wants used (see connectors::app_hint_block).
    let app_hint: Option<String> = match body.get("app_hint") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.trim().to_string()),
        Some(Value::String(_)) => None,
        Some(_) => return Err(ApiError::bad_request("app_hint must be a string")),
    };
    // Session isolation (A2-W3-02): reject server-owned session ids
    // that do not belong to this bot BEFORE the session is used for
    // anything (image save/load, history/plan injection, persistence)
    // and before the provider-configured 503 check.
    validate_chat_session(&client_session_id, bot_id.as_deref())?;
    let bot_ctx = resolve_bot_context(&state, bot_id.as_deref(), Some(&prompt))?;
    let (bot_system_prompt, bot_tools) = (bot_ctx.system_prompt, bot_ctx.tools);
    // Primary Bot (design §3.2/Q5): when the selected bot is the
    // roster's designated primary, its coordination block is
    // appended AFTER the composed prompt (route layer — the
    // prompt-cache section order is untouched) and its turns always
    // take the agent path (S4). The bot-less main chat (S3) never
    // gets the block: there is no bot to coordinate as.
    let primary_block = bot_id
        .as_deref()
        .filter(|id| !id.is_empty())
        .and_then(|id| super::bots::primary_block_for_turn(&state, id));
    let force_agent = primary_block.is_some();
    let bot_system_prompt = match &primary_block {
        Some(block) => super::bots::with_primary_block(bot_system_prompt, block),
        None => bot_system_prompt,
    };
    // App focus block: appended at the same route layer as the
    // primary block, after it — an unknown connector id resolves to
    // no block and the turn is exactly as before.
    let app_hint_block = match &app_hint {
        Some(id) => super::connectors::app_hint_block(id).await,
        None => None,
    };
    let bot_system_prompt = match &app_hint_block {
        Some(block) => super::bots::with_primary_block(bot_system_prompt, block),
        None => bot_system_prompt,
    };
    // Attachments for this turn: the `images` array is mixed —
    // images become vision input (persisted for the session; a turn
    // without images re-attaches the session's latest batch so
    // follow-ups still see the picture), while videos are NOT vision
    // input: `validate_attachments` has already decoded and stored
    // them under `$DIAS_HOME/uploads/`, and the reference line
    // appended to the turn's text below is how the bot reaches them
    // (via `video_analyze` on the path) — riding the text also keeps
    // the path visible to follow-up turns through the history.
    let turn_attachments = match body.get("images") {
        None | Some(Value::Null) => crate::server::attachments::TurnAttachments::default(),
        Some(raw) => crate::server::attachments::validate_attachments(raw)
            .map_err(ApiError::bad_request)?,
    };
    let mut images: Vec<crate::harness::types::MessageImage> = turn_attachments.images;
    if prompt.trim().is_empty() && images.is_empty() && turn_attachments.video_paths.is_empty() {
        return Err(ApiError::bad_request("prompt is required"));
    }
    let prompt = crate::server::attachments::append_video_references(
        &prompt,
        &turn_attachments.video_paths,
    );
    // Session scoping (cross-bot isolation): from here on the turn
    // uses ONLY the bot-scoped session id — history load/store,
    // images, plan, auto-compact, turn lock and cancellation are
    // all keyed by it, so two bots sharing one plain client id can
    // never see each other's turns. The response returns this
    // scoped id as `session_id` (the conversation's canonical id);
    // echoing it back resolves to itself (see `scoped_session_id`).
    let session_id = scoped_session_id(&client_session_id, bot_id.as_deref());
    if session_id != client_session_id {
        claim_legacy_session(&state, &client_session_id, &session_id);
    }
    let had_new_images = !images.is_empty();
    // NOTE: persisting / loading the image batch is deferred until
    // after TurnPool intake (below) assigns this turn's `turn_id`:
    // the batch is stored under a turn-scoped key so parallel turns
    // cannot overwrite each other's pictures mid-flight, and is
    // promoted to the session's latest batch when the turn commits.

    // Identity scope for the turn: when a bot is selected, its
    // identity-sensitive tools (browser_*, remember_fact, goal_*,
    // bot_brief, create_bot) must run as THAT bot — the same
    // scoping the bot-message route, group turns and the channel
    // runner all apply. This route missed it, so a desktop chat's
    // browser work silently landed in the shared "default" browser
    // context (the selected bot's own live view stayed blank) and
    // its memory/goal writes had no bot identity at all.
    let factory_ctx = bot_id
        .as_deref()
        .filter(|id| !id.is_empty())
        .and_then(|id| {
            state
                .storage
                .get_bot(id)
                .map(|bot| super::bots::bot_factory_context(&state, None, id, &bot.name))
        });

    // Role-map note context for the turn (Primary Bot P2): with a
    // bot selected, the `primary_note` tool can reach its executor;
    // the executor itself refuses every caller that is not the
    // designated primary, so this is scoped for any selected bot.
    let note_ctx = bot_id
        .as_deref()
        .filter(|id| !id.is_empty())
        .map(|id| super::bots::primary_note_context(&state, id));

    // Cold-DM context for the turn: with a bot selected, that bot
    // may also open a cold DM to a teammate (`dm_bot`) from this 1:1
    // chat. Built here (AppState lives here) and scoped inside
    // `execute_dm_turn` next to the factory context.
    let dm_ctx = bot_id
        .as_deref()
        .filter(|id| !id.is_empty())
        .and_then(|id| {
            state.storage.get_bot(id).map(|bot| {
                super::bot_groups::cold_dm_context_with_origin(
                    &state,
                    id,
                    &bot.name,
                    crate::groups::dm::DmOrigin::Direct,
                    Some(prompt.clone()),
                )
            })
        });

    // -- session + brain ---------------------------------------------------
    state
        .harness
        .load_session(&session_id)
        .map_err(|e| ApiError::new(axum::http::StatusCode::INTERNAL_SERVER_ERROR, format!("failed to load session: {e}")))?;
    if !state.harness.is_configured() {
        // No provider configured → 503, checked before the lock (mirrors
        // Python's `brain is None` branch, with the message naming the
        // actual missing piece: the provider, not the brain).
        return Err(ApiError::new(
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            NOT_CONFIGURED_MESSAGE,
        ));
    }

    // -- TurnPool intake (parallel-chat P1, design §2.1/§2.2) ------------
    // Every accepted message becomes an independent turn: the pool
    // assigns its `turn_id` + per-conversation `seq` atomically here
    // and either grants it a running slot under the budgets
    // (per-conversation 3 / per-bot 4 / global 8) or queues it FIFO
    // per conversation. The only intake refusal left is a full queue
    // (>10 waiting for this conversation) → 429 "turn queue full".
    let turn_key = crate::server::state::chat_turn_key(&session_id);
    let ticket = match state.pool.begin(&turn_key, bot_id.as_deref()) {
        Ok(t) => t,
        Err(crate::server::turn_pool::QueueFull) => {
            return Err(ApiError::new(
                axum::http::StatusCode::TOO_MANY_REQUESTS,
                "turn queue full",
            ));
        }
    };
    let turn_id = ticket.turn_id.clone();
    let turn_seq = ticket.seq;

    // Record the session row (idempotent) so `GET /api/sessions` lists the
    // real conversations instead of always answering empty. Placed after the
    // 503/429 gates: only turns that actually run create sessions.
    state.storage.touch_session(&session_id);

    // Turn-scoped image batch (design §2.2): new images persist
    // under THIS turn's key, so a parallel sibling's batch cannot
    // overwrite them mid-flight; the batch becomes the session's
    // latest when this turn commits (see `execute_dm_turn`). A turn
    // without new images re-attaches the session's latest committed
    // batch, as before.
    if had_new_images {
        crate::server::attachments::save_session_images(
            &turn_image_key(&session_id, &turn_id),
            &images,
        );
    } else {
        images = crate::server::attachments::load_session_images(&session_id);
    }

    // Persist the user message at INTAKE (the pattern this route has
    // always used), so the transcript shows every accepted message
    // in arrival (seq) order even before any reply lands. The
    // history SNAPSHOT the model sees is built later, inside the
    // turn task at the moment the turn actually starts (after its
    // pool grant) — see `execute_dm_turn`.
    let stored_prompt = if had_new_images {
        format!("{prompt} [\u{1F4F7}]")
    } else {
        prompt.clone()
    };
    // Auto-compact: if the stored history outgrew the budget,
    // summarize it in place first so the injected window keeps the
    // summary instead of silently dropping the oldest context. Runs
    // before this turn's message is persisted so the in-flight
    // message is never folded into the summary. Best-effort — never
    // fails the turn. Parallel-chat guard (design §2.2): compact
    // rewrites history in place, so it runs ONLY when no other turn
    // of this conversation is in flight; with a sibling flying it is
    // skipped for this intake (compact is best-effort by contract).
    // `begin` already counted THIS turn (a free slot is reserved in
    // place), so a running count of 1 means no sibling is flying.
    let siblings_in_flight = state.pool.running_count(&turn_key) > 1
        || state.pool.turns_for(&turn_key).len() > 1;
    if !siblings_in_flight {
        super::misc::maybe_auto_compact(&state, &session_id).await;
    }
    state
        .storage
        .append_session_message(&session_id, "user", &stored_prompt);

    let wants_sse = headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.contains("text/event-stream"))
        .unwrap_or(false);

    // Everything the detached turn task needs. The task owns the
    // pool ticket (and, after the grant, the permit), the cancel
    // registration and the reply persistence, exactly as the old
    // task owned the turn lock.
    let job = DmTurnJob {
        state: state.clone(),
        ticket,
        session_id: session_id.clone(),
        raw_prompt: prompt,
        strategy: strategy.clone(),
        system_prompt: bot_system_prompt,
        tool_index_at: bot_ctx.tool_index_at,
        tools: bot_tools,
        mode,
        bot_id: bot_id.clone(),
        force_agent,
        images,
        had_new_images,
        factory_ctx,
        dm_ctx,
        note_ctx,
    };

    // Both response shapes run the turn in a DETACHED task (the
    // pattern the group route established): the task owns the turn
    // lock, the cancel registration and the reply persistence, so a
    // client disconnect — webview teardown, network reset — can no
    // longer kill a DM turn mid-flight or lose its reply. The JSON
    // handler awaits the task's outcome through a oneshot; the SSE
    // response is a pure observer of the task's event channel.
    if wants_sse {
        let (wire_tx, wire_rx) = tokio::sync::mpsc::unbounded_channel::<ChatWireEvent>();
        let task_session = session_id.clone();
        let task_strategy = strategy.clone();
        let task_turn_id = turn_id.clone();
        tokio::spawn(async move {
            // The pool permit lives and dies with the TASK: dropping
            // the SSE stream (client gone) does not release it early
            // and does not strand it after the turn either.
            let outcome = execute_dm_turn(job, Some(wire_tx.clone())).await;
            match outcome.result {
                Ok(r) => {
                    let used = if r.strategy.is_empty() {
                        task_strategy
                    } else {
                        r.strategy
                    };
                    // Reply commit carries the turn identity
                    // (parallel-chat §2.2): clients pair this reply
                    // with the user message of the same `turn_id`;
                    // older clients ignore the new fields.
                    let _ = wire_tx.send(ChatWireEvent::Message(json!({
                        "text": r.reply,
                        "turn_id": task_turn_id,
                        "reply_to": task_turn_id,
                    })));
                    let _ = wire_tx.send(ChatWireEvent::Done(json!({
                        "session_id": task_session,
                        "strategy": used,
                        "errors": r.errors,
                        "sources": outcome.retrieval.sources_json(),
                        "retrieval": outcome.retrieval.retrieval_json(),
                        "turn_id": task_turn_id,
                        "seq": turn_seq,
                        "reply_to": task_turn_id,
                    })));
                }
                Err(e) => {
                    let msg = match e {
                        TurnError::NotConfigured => NOT_CONFIGURED_MESSAGE.to_string(),
                        TurnError::Failed(m) => friendly_turn_error(&m),
                        TurnError::FailedWithLlm { msg, err } => {
                            friendly_llm_turn_error(&msg, &err)
                        }
                    };
                    let _ = wire_tx.send(ChatWireEvent::Error(json!({
                        "error": msg,
                        "turn_id": task_turn_id,
                    })));
                }
            }
        });
        // Observer stream: the same event sequence the old inline
        // stream produced — `status {phase:"thinking"}` first (now
        // also carrying this turn's `turn_id`/`seq`), one `status`
        // per turn phase in order, then `message` + `done` (or a
        // single `error`). Dropping it only drops the receiver;
        // the turn task above is unaffected.
        let stream = futures_util::stream::unfold(
            (wire_rx, false, turn_id.clone(), turn_seq),
            |(mut rx, started, tid, seq)| async move {
                if !started {
                    return Some((
                        Ok::<Event, axum::Error>(sse_event(
                            "status",
                            &json!({ "phase": "thinking", "turn_id": tid, "seq": seq }),
                        )),
                        (rx, true, tid, seq),
                    ));
                }
                match rx.recv().await {
                    Some(wire) => Some((
                        Ok::<Event, axum::Error>(wire.into_event()),
                        (rx, true, tid, seq),
                    )),
                    None => None,
                }
            },
        );
        Ok(Sse::new(stream).into_response())
    } else {
        let (done_tx, done_rx) = tokio::sync::oneshot::channel::<DmTurnOutcome>();
        tokio::spawn(async move {
            let outcome = execute_dm_turn(job, None).await;
            // A dropped receiver (client gone) is fine: the turn has
            // already persisted its reply inside execute_dm_turn.
            let _ = done_tx.send(outcome);
        });
        let outcome = done_rx.await.unwrap_or_else(|_| DmTurnOutcome {
            result: Err(TurnError::Failed("turn task failed".to_string())),
            retrieval: crate::tools::retrieval::RetrievalSnapshot::default(),
        });
        let result = outcome.result.map_err(|e| match e {
            TurnError::NotConfigured => ApiError::new(
                axum::http::StatusCode::SERVICE_UNAVAILABLE,
                NOT_CONFIGURED_MESSAGE,
            ),
            TurnError::Failed(msg) => {
                state.api_log(format!("chat turn failed: {msg}"));
                ApiError::new(
                    axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                    friendly_turn_error(&msg),
                )
            }
            TurnError::FailedWithLlm { msg, err } => {
                state.api_log(format!("chat turn failed: {msg}"));
                ApiError::new(
                    axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                    friendly_llm_turn_error(&msg, &err),
                )
            }
        })?;
        // The reply was already cleaned and persisted exactly once
        // by the turn task; `result.reply` is that cleaned text.
        let reply = result.reply;
        let used_strategy = if result.strategy.is_empty() {
            strategy
        } else {
            result.strategy
        };
        let retrieval = outcome.retrieval;
        Ok(Json(json!({
            "reply": reply,
            "session_id": session_id,
            "strategy": used_strategy,
            "errors": result.errors,
            "sources": retrieval.sources_json(),
            "retrieval": retrieval.retrieval_json(),
            // Reply commit identity (parallel-chat §2.2): this reply
            // answers the user message accepted as turn `turn_id`
            // (`reply_to` names that same turn); older clients
            // ignore the new fields.
            "turn_id": turn_id,
            "seq": turn_seq,
            "reply_to": turn_id,
        }))
        .into_response())
    }
}

// ---------------------------------------------------------------------------
// Detached DM turn execution (SSE + JSON): the turn runs in a spawned
// task (see `chat()`), which owns the pool permit, the cancel scope and
// the reply persistence. The task forwards each real step the turn
// reports (reasoning → tool calls → writing) to the SSE observer as a
// `status` wire event, in order, and finishes with the terminal
// `message` + `done` (or a single `error`). A client disconnect drops
// only the observer's receiver — the task, its turn and its
// persistence are unaffected.
// ---------------------------------------------------------------------------

/// One event from the spawned turn task to the SSE observer stream.
/// The observer renders each variant with the exact SSE event name
/// and payload shape the pre-refactor inline stream produced, so the
/// frontend's stream contract is unchanged.
enum ChatWireEvent {
    /// A turn phase: rendered as `event: status`.
    Status(Value),
    /// The final reply text: rendered as `event: message`.
    Message(Value),
    /// Terminal success: rendered as `event: done`.
    Done(Value),
    /// Terminal failure: rendered as `event: error`.
    Error(Value),
}

impl ChatWireEvent {
    fn into_event(self) -> Event {
        match self {
            ChatWireEvent::Status(v) => sse_event("status", &v),
            ChatWireEvent::Message(v) => sse_event("message", &v),
            ChatWireEvent::Done(v) => sse_event("done", &v),
            ChatWireEvent::Error(v) => sse_event("error", &v),
        }
    }
}

/// The completed outcome of one DM turn, produced by the spawned
/// task. For an `Ok` result the reply has already been cleaned
/// (`result.reply` IS the cleaned text) and persisted exactly once
/// by [`execute_dm_turn`] — callers must not persist it again.
struct DmTurnOutcome {
    result: Result<TurnResult, TurnError>,
    /// Retrieval snapshot for the response's `sources` / `retrieval`
    /// fields (JSON body / SSE `done` event).
    retrieval: crate::tools::retrieval::RetrievalSnapshot,
}

/// The attachment-store key for one turn's own image batch
/// (parallel-chat §2.2): batches are saved per turn at intake and
/// promoted to the session's latest batch when the turn commits,
/// so parallel turns never overwrite each other's pictures.
fn turn_image_key(session_id: &str, turn_id: &str) -> String {
    format!("{session_id}__turn_{turn_id}")
}

/// Everything one detached DM turn task needs, assembled by the
/// `chat` handler at intake. The task owns the pool ticket (and,
/// after the grant, the permit), the cancel registration and the
/// reply persistence.
struct DmTurnJob {
    state: AppState,
    ticket: crate::server::turn_pool::TurnTicket,
    session_id: String,
    /// The user's message as sent (history/plan/DM blocks are
    /// prepended at turn start, inside the task — see below).
    raw_prompt: String,
    strategy: String,
    system_prompt: Option<String>,
    tool_index_at: Option<usize>,
    tools: BotTools,
    mode: Option<String>,
    bot_id: Option<String>,
    force_agent: bool,
    /// This turn's effective image batch (its own new images, or
    /// the session's latest committed batch loaded at intake).
    images: Vec<crate::harness::types::MessageImage>,
    had_new_images: bool,
    factory_ctx: Option<crate::groups::bot_factory::BotFactoryContext>,
    dm_ctx: Option<crate::groups::dm::DmContext>,
    note_ctx: Option<crate::groups::primary_map::PrimaryNoteContext>,
}

/// Run one DM turn to completion — the single execution path behind
/// both `/api/chat` response shapes.
///
/// - Pool grant: the task first waits for its TurnPool grant (FIFO
///   per conversation, budgeted) — the turn STARTS at the grant.
///   Its history snapshot is built at that moment (design §2.2):
///   every user message appended at intake and every reply
///   committed before then are in; parallel siblings' replies are
///   NOT — parallel replies are independent answers, paired back to
///   their questions by `turn_id` when they commit.
/// - Cancellation: the turn runs under
///   [`scope_turn_parallel`](crate::harness::cancel::scope_turn_parallel)
///   with its own `turn_id` (and the turn-meta scope alongside), so
///   `POST /api/turns/cancel` can stop THIS turn by `turn_id`, or
///   every turn of the session by `session_id`. The registration
///   lives in THIS task, not in any HTTP stream, so a disconnect
///   can neither cancel the turn nor strand the registration (the
///   scope's drop guard cleans up on every exit path of the task).
/// - Phases: when `wire` is given, the turn's progress sender feeds
///   an in-task forward loop: phases are sent to the observer in
///   arrival order, and any phase still buffered when the turn lands
///   is drained BEFORE this function returns, so the caller queues
///   the terminal events strictly after the last phase.
/// - Persistence: on success the plan is settled (per-turn — see
///   [`settle_session_plan`]) and the cleaned reply is appended to
///   the session exactly once, here — never by the observer or the
///   handler. A turn stopped before producing anything leaves no
///   phantom empty reply. Failures persist nothing.
async fn execute_dm_turn(
    job: DmTurnJob,
    wire: Option<tokio::sync::mpsc::UnboundedSender<ChatWireEvent>>,
) -> DmTurnOutcome {
    let DmTurnJob {
        state,
        ticket,
        session_id,
        raw_prompt,
        strategy,
        system_prompt,
        tool_index_at,
        tools,
        mode,
        bot_id,
        force_agent,
        images,
        had_new_images,
        factory_ctx,
        dm_ctx,
        note_ctx,
    } = job;
    let harness = state.harness.clone();
    let storage = state.storage.clone();
    // The turn's bot, captured before `req` is built: the role-map
    // tally at the end of this function keys on it.
    let turn_bot_id = bot_id.clone().unwrap_or_default();
    let turn_id = ticket.turn_id.clone();
    let turn_seq = ticket.seq;
    let turn_key = crate::server::state::chat_turn_key(&session_id);

    // Wait for the pool grant: queued turns block only this task.
    // The permit is held for the whole turn and released on drop —
    // completion, failure, or the task being dropped alike.
    let _permit = state.pool.grant(ticket).await;

    // -- Snapshot at turn start (design §2.2) -----------------------
    // Inject the recent history so the model actually remembers
    // this conversation: every user message persisted at intake and
    // every reply committed before this start. Without this the
    // main chat was stateless: every turn saw only the current
    // prompt, while the bot-message route (bots.rs) already
    // persisted + injected.
    let history_block = super::bots::prompt_history(storage.as_ref(), &session_id);
    // Plan re-injection: if an earlier turn of this session left a
    // plan unfinished, its open steps ride in the prompt so the work
    // is resumed where it stopped instead of the plan dying with its
    // turn. Empty when there is no open plan. The plan block sits
    // AFTER the history block (cache seating, 2026-11-15): plan steps
    // check off as work progresses, so the plan text churns between
    // turns — seated ahead of the history it would invalidate the
    // history block's cached prefix on every implicit-cache route,
    // while behind it the (anchored, append-only) history keeps its
    // prefix and only the plan + current message are re-billed.
    let plan_block = crate::tools::plan::open_plan_block(&session_id);
    // DM results return path (design §3.5/Q6): the terminal results
    // of this bot's GLOBAL DMs ride the prompt prefix between the
    // history and plan blocks — the same relative order as the group
    // prefix — so an async or late cold-DM reply reaches the sender
    // in its 1:1 chat instead of silently never surfacing. Empty
    // for the bot-less main chat and when nothing is deliverable.
    let dm_block = bot_id
        .as_deref()
        .filter(|id| !id.is_empty())
        .map_or(String::new(), |id| {
            super::bot_groups::global_dm_results_block(&state, id)
        });
    let prompt = format!("{history_block}{dm_block}{plan_block}{raw_prompt}");

    let mut req = TurnRequest {
        prompt,
        strategy,
        session_id: session_id.clone(),
        system_prompt,
        tool_index_at,
        tools,
        progress: None,
        provider_override: None,
        mode,
        bot_id,
        force_agent,
        images: images.clone(),
    };

    // Per-turn retrieval collector: installed ONLY by this route
    // (group/channel turns never set one, so their tools record
    // nothing and their responses stay unchanged). The web tools
    // record into it as they execute; the snapshot becomes the
    // response's `sources` / `retrieval` fields.
    let retrieval = RetrievalCollector::new();
    // The turn reports each real step into this channel when the
    // client is streaming; the forward loop below turns them into
    // `status` wire events while the turn runs.
    let mut phase_rx = wire.as_ref().map(|_| {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<crate::harness::TurnPhase>();
        req.progress = Some(tx);
        rx
    });
    let meta = crate::server::turn_pool::TurnMeta {
        turn_id: turn_id.clone(),
        seq: turn_seq,
        key: turn_key.clone(),
    };
    let scoped = crate::harness::cancel::scope_turn_parallel(
        &turn_key,
        &turn_id,
        crate::server::turn_pool::scope_turn_meta(meta, async {
        RETRIEVAL_CONTEXT
            .scope(retrieval.clone(), async {
                let turn = async {
                    let run = async {
                        match factory_ctx {
                            Some(ctx) => BOT_FACTORY_CONTEXT.scope(ctx, harness.run_turn(req)).await,
                            None => harness.run_turn(req).await,
                        }
                    };
                    // Only the current owner request, never a historical marker or tool output.
                    let run = crate::tools::retrieval::OWNER_INPUT.scope(raw_prompt, run);
                    // Role-map note scope (Primary Bot P2): the
                    // `primary_note` tool rides the turn next to the
                    // bot-factory context; its executor refuses any
                    // caller that is not the designated primary.
                    match note_ctx {
                        Some(nctx) => {
                            crate::groups::primary_map::PRIMARY_NOTE_CONTEXT
                                .scope(nctx, run)
                                .await
                        }
                        None => run.await,
                    }
                };
                // Cold-DM scope: the selected bot may open a cold DM
                // to a teammate (`dm_bot`) from this 1:1 turn.
                match dm_ctx {
                    Some(dctx) => crate::groups::dm::DM_CONTEXT.scope(dctx, turn).await,
                    None => turn.await,
                }
            })
            .await
        }),
    );
    tokio::pin!(scoped);
    // Poll the turn while forwarding its phases in order. Both
    // channels are unbounded, so forwarding never blocks the turn;
    // when the observer is gone the sends simply fail and are
    // ignored — the turn continues regardless.
    let result = {
        let mut phases_open = phase_rx.is_some();
        loop {
            tokio::select! {
                biased;
                maybe_phase = async {
                    match phase_rx.as_mut() {
                        Some(rx) => rx.recv().await,
                        None => std::future::pending().await,
                    }
                }, if phases_open => {
                    match maybe_phase {
                        Some(phase) => {
                            if let Some(w) = &wire {
                                let _ = w.send(ChatWireEvent::Status(phase_payload(&phase)));
                            }
                        }
                        None => phases_open = false,
                    }
                }
                res = scoped.as_mut() => break res,
            }
        }
    };
    // Drain any phases the turn reported just before landing (the
    // progress sender is dropped with the completed turn future, so
    // everything it sent is already buffered here) — terminal events
    // are queued by the caller only after this returns.
    if let (Some(rx), Some(w)) = (&mut phase_rx, &wire) {
        while let Ok(phase) = rx.try_recv() {
            let _ = w.send(ChatWireEvent::Status(phase_payload(&phase)));
        }
    }
    // The turn has ended (successfully or not): settle this turn's
    // own plan steps before the reply is persisted (per-turn
    // settle — a sibling still flying keeps its steps untouched).
    settle_session_plan(&state.pool, &turn_key, &session_id, &turn_id);
    let result = match result {
        Ok(mut r) => {
            // Clean the reply (strip raw tool/JSON dumps) BEFORE it
            // is persisted or emitted, so history and the live view
            // agree. Persisted exactly once, here in the task. A turn
            // stopped before producing anything leaves no phantom
            // empty reply.
            let stopped_empty =
                r.errors.contains_key("cancelled") && r.reply.trim().is_empty();
            let reply = clean_dm_reply(&r.reply);
            if !stopped_empty {
                storage.append_session_message(&session_id, "assistant", &reply);
                // Commit point (design §2.2): this turn's image
                // batch becomes the session's latest batch, and the
                // turn-scoped copy is dropped.
                if had_new_images {
                    crate::server::attachments::save_session_images(&session_id, &images);
                    crate::server::attachments::delete_session_images(
                        &turn_image_key(&session_id, &turn_id),
                    );
                }
            }
            r.reply = reply;
            Ok(r)
        }
        Err(e) => {
            // A failed turn commits nothing: drop its turn-scoped
            // image batch so no orphan batch lingers.
            if had_new_images {
                crate::server::attachments::delete_session_images(
                    &turn_image_key(&session_id, &turn_id),
                );
            }
            Err(e)
        }
    };
    // Primary Bot role map (design §3.4/Q10): the primary's 1:1
    // turn just ended — fold the DM rows it sent into its overlay.
    // Runs on success and failure alike (DMs sent by a turn that
    // later failed still happened), and is a no-op for the bot-less
    // main chat and for any bot that is not the designated primary.
    if !turn_bot_id.is_empty() {
        super::bots::tally_primary_overlay(&*storage, &turn_bot_id);
    }
    DmTurnOutcome {
        result,
        retrieval: retrieval.snapshot(),
    }
}
