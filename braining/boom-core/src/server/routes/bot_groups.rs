//! Bot-group routes (multi-bot chat rooms):
//! `GET`/`POST /api/bot-groups`, `GET`/`DELETE /api/bot-groups/{id}`,
//! `POST /api/bot-groups/{id}/bots`, `DELETE /api/bot-groups/{id}/bots/{bot_id}`,
//! `POST /api/bot-groups/{id}/message`.
//!
//! GROUP SUNSET: group chats are READ-ONLY. Creating a group, posting a
//! message (owner or bot dispatch), changing members or the chief, and
//! toggling reactions all refuse with the stable
//! [`group_read_only_error`] (HTTP 410, `error: "group_read_only"`).
//! Reads (list / detail / messages / DMs) keep working, and the owner
//! can still delete a group outright or hide it from the sidebar
//! (`POST /api/bot-groups/{id}/hidden`). The way forward from a group
//! is `POST /api/bot-groups/{id}/continue` — "Continue with a Bot" —
//! which opens the 1:1 DM with one member bot and carries the group's
//! last messages into that DM as seeded context.
//!
//! Historically the message endpoint fanned a message out to every bot
//! in the group (except the sender): each bot generated its reply
//! through the real harness turn, in group order, and every message —
//! the incoming one and each reply — was persisted to the group's log.
//! That dispatch machinery remains below, unreachable: the sunset
//! guard sits at the route AND at the dispatch entry, so no caller —
//! HTTP or internal — can post into a group any more.

use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response, Sse},
    Json,
};
use serde_json::{json, Value};

use super::super::{
    normalize_str_list,
    state::{AppState, Bot, BotGroup, BotGroupMessage, GroupMessageMeta, GroupPlanStep, ProviderOverride, TurnRequest},
    ApiError, JsonBody, StorageError,
};
use super::chat::{friendly_turn_error, resolve_bot_context, NOT_CONFIGURED_MESSAGE, PERSONALITY_RULE};
use crate::groups::{
    chief_system_prompt, parse_handoffs, resolve_handoff_target_for_actor, roster_line,
    sanitize_group_text, specialist_group_prompt, strip_handoff_lines,
    GROUP_FIRST_LIGHT_RULE, GROUP_FIRST_LIGHT_TRIAGE, GROUP_LIGHT_RULE, GROUP_SOCIAL_RULE,
    GROUP_WORK_RULE,
};
use crate::groups::dm::{
    check_cold_dm_caps, dm_ack_text, dm_mandate_block, dm_recipient_prompt,
    is_acknowledgeable_assignment, register_dm_wait, validate_dm_request, BotDM, DmContext,
    DmExecutor, DmOrigin, DmStatus, DmStrength, DM_CONTEXT, DM_RECIPIENT_LEASH_SECS,
};
use crate::server::work_contract::{
    self, ActiveWork, Verdict, WorkContract, ACTIVE_WORK,
};
use crate::server::TurnError;
use std::sync::Arc;

/// Shared live-event sink for a group message turn: JSON phase
/// events (already tagged with the acting bot) streamed to the
/// client over SSE. `None` on the plain JSON path — turns then run
/// exactly as before, with no per-bot progress channel.
type GroupProgress = Option<tokio::sync::mpsc::UnboundedSender<Value>>;

fn emit_group_event(progress: &GroupProgress, event: Value) {
    if let Some(tx) = progress {
        let _ = tx.send(event);
    }
}

fn sse_event(name: &str, payload: &Value) -> axum::response::sse::Event {
    axum::response::sse::Event::default()
        .event(name)
        .data(serde_json::to_string(payload).unwrap_or_default())
}

/// Machine-readable code carried by every group-sunset refusal. The
/// body shape is `{"error": "group_read_only", "message": <human>}`:
/// `error` is the stable code clients branch on, `message` is the
/// human-readable explanation.
pub(crate) const GROUP_READ_ONLY_CODE: &str = "group_read_only";

/// Human-readable half of the sunset refusal.
pub(crate) const GROUP_READ_ONLY_MESSAGE: &str =
    "Group chats are read-only. Groups can no longer be created or posted to — \
     open the group and use \"Continue with a Bot\" to keep talking to one of \
     its bots in a 1:1 chat instead.";

/// The ONE sunset refusal used by every blocked group write path —
/// creation, message posts (owner + bot dispatch), membership/chief
/// changes and reactions — so clients see a single stable contract:
/// HTTP 410 Gone (the group-chat feature is gone; the data is not).
pub(crate) fn group_read_only_error() -> ApiError {
    ApiError::new(StatusCode::GONE, GROUP_READ_ONLY_CODE)
        .with_extra(json!({ "message": GROUP_READ_ONLY_MESSAGE }))
}

/// The sunset switch itself: group chats are read-only, for every
/// group, unconditionally. Every write path below — the HTTP routes
/// and the internal dispatch entry — checks this one seam first, so
/// the policy lives in exactly one place.
pub(crate) fn groups_read_only() -> bool {
    true
}

fn storage_error(e: StorageError) -> ApiError {
    match e {
        StorageError::NotFound(msg) => ApiError::not_found(msg),
        StorageError::Invalid(msg) => ApiError::bad_request(msg),
        StorageError::Internal(_) => {
            ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "bot group storage failed")
        }
    }
}

fn turn_error(e: TurnError) -> ApiError {
    match e {
        TurnError::NotConfigured => ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            NOT_CONFIGURED_MESSAGE,
        ),
        TurnError::Failed(msg) => {
            ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                friendly_turn_error(&msg),
            )
        }
        TurnError::FailedWithLlm { msg, err } => ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            super::chat::friendly_llm_turn_error(&msg, &err),
        ),
    }
}

/// Group size limits: a group holds 2–6 Bots.
pub const GROUP_MIN_BOTS: usize = 2;
pub const GROUP_MAX_BOTS: usize = 6;

/// Cap on specialist/handoff turns in a single group dispatch
/// (chief flow waves and the fan-out / mention handoff loops).
const MAX_SPECIALIST_TURNS: usize = 8;

/// Per-bot failure entry for group dispatch replies: a single bot's
/// failed turn is reported in place instead of aborting the whole
/// dispatch (no reply is faked or persisted for the failed bot).
fn failed_reply(bot_id: &str, bot_name: &str, err: &ApiError) -> Value {
    json!({
        "bot_id": bot_id,
        "bot_name": bot_name,
        "reply": "",
        "error": err.message(),
        "failed": true,
    })
}

/// `POST /api/bot-groups` — SUNSET: group creation is disabled. Every
/// request refuses with 410 `group_read_only`, whatever the body.
pub async fn create_bot_group(
    State(state): State<AppState>,
    JsonBody(body): JsonBody,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    if groups_read_only() {
        return Err(group_read_only_error());
    }
    let name = match body.get("name").and_then(|v| v.as_str()) {
        Some(n) if !n.trim().is_empty() => n.trim().to_string(),
        _ => return Err(ApiError::bad_request("name is required")),
    };
    let mut bot_ids = match body.get("bot_ids") {
        None | Some(Value::Null) => Vec::new(),
        Some(v) => normalize_str_list(v, "bot_ids").map_err(ApiError::bad_request)?,
    };
    {
        let mut seen = std::collections::HashSet::new();
        bot_ids.retain(|id| seen.insert(id.clone()));
    }
    if bot_ids.len() < GROUP_MIN_BOTS {
        return Err(ApiError::bad_request(format!(
            "a group needs at least {GROUP_MIN_BOTS} bots"
        )));
    }
    if bot_ids.len() > GROUP_MAX_BOTS {
        return Err(ApiError::bad_request(format!(
            "a group holds at most {GROUP_MAX_BOTS} bots"
        )));
    }
    match state.storage.create_bot_group(&name, bot_ids) {
        Ok(group) => Ok((StatusCode::CREATED, Json(json!({ "ok": true, "group": group })))),
        Err(e) => Err(storage_error(e)),
    }
}

/// `GET /api/bot-groups` → `{groups, count}`.
pub async fn list_bot_groups(State(state): State<AppState>) -> Json<Value> {
    let groups = state.storage.list_bot_groups();
    Json(json!({ "groups": groups, "count": groups.len() }))
}

/// `GET /api/bot-groups/{id}` → 200 `{ok: true, group, messages}`;
/// missing → 404.
pub async fn get_bot_group(
    State(state): State<AppState>,
    Path(group_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let group = state
        .storage
        .get_bot_group(&group_id)
        .ok_or_else(|| ApiError::not_found(format!("bot group not found: '{group_id}'")))?;
    // Enrich messages that carried images: history renders the photos
    // from data URLs (the same shape the live bubble uses).
    let messages: Vec<Value> = state
        .storage
        .list_bot_group_messages(&group_id)
        .into_iter()
        .map(|m| {
            let mut v = serde_json::to_value(&m).unwrap_or(Value::Null);
            let imgs =
                crate::server::attachments::load_session_images(&format!("groupmsg_{}", m.id));
            if !imgs.is_empty() {
                if let Some(obj) = v.as_object_mut() {
                    obj.insert(
                        "images".to_string(),
                        json!(
                            imgs.iter()
                                .map(|i| format!("data:{};base64,{}", i.mime, i.data_base64))
                                .collect::<Vec<_>>()
                        ),
                    );
                }
            }
            v
        })
        .collect();
    Ok(Json(json!({ "ok": true, "group": group, "messages": messages })))
}

/// `DELETE /api/bot-groups/{id}` → 200 `{ok: true}` (also deletes the
/// group's messages); missing → 404.
pub async fn delete_bot_group(
    State(state): State<AppState>,
    Path(group_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    // Image batches belong to the group's messages; drop them with it.
    for m in state.storage.list_bot_group_messages(&group_id) {
        crate::server::attachments::delete_session_images(&format!("groupmsg_{}", m.id));
    }
    crate::server::attachments::delete_session_images(&format!("grouplast_{group_id}"));
    if !state.storage.delete_bot_group(&group_id) {
        return Err(ApiError::not_found(format!(
            "bot group not found: '{group_id}'"
        )));
    }
    Ok(Json(json!({ "ok": true })))
}

/// `DELETE /api/bot-groups/{id}/messages` → 200 `{ok: true}`: wipe the
/// group's whole message history (messages, their reactions and image
/// attachments) while keeping the group and its members. Backs the group
/// composer's `/new` and `/clear` commands. 404 for an unknown group.
pub async fn clear_bot_group_messages(
    State(state): State<AppState>,
    Path(group_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    // SUNSET: clearing would DELETE group history — the sunset keeps
    // history readable and deletes nothing, so the wipe refuses with
    // the same stable error as every other group write. (Deleting the
    // group outright stays available as the owner's explicit action.)
    if groups_read_only() {
        return Err(group_read_only_error());
    }
    if state.storage.get_bot_group(&group_id).is_none() {
        return Err(ApiError::not_found(format!(
            "bot group not found: '{group_id}'"
        )));
    }
    for m in state.storage.list_bot_group_messages(&group_id) {
        crate::server::attachments::delete_session_images(&format!("groupmsg_{}", m.id));
    }
    crate::server::attachments::delete_session_images(&format!("grouplast_{group_id}"));
    state.storage.clear_bot_group_messages(&group_id);
    Ok(Json(json!({ "ok": true })))
}

/// `POST /api/bot-groups/{id}/bots` — body `{bot_id}` → 200
/// `{ok: true, group}`. Missing group → 404, unknown bot → 404,
/// missing `bot_id` → 400. Adding a bot that is already a member is a
/// no-op success.
pub async fn add_bot_to_group(
    State(state): State<AppState>,
    Path(group_id): Path<String>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    // SUNSET: membership is frozen — a read-only group cannot gain members.
    if groups_read_only() {
        return Err(group_read_only_error());
    }
    let bot_id = match body.get("bot_id").and_then(|v| v.as_str()) {
        Some(id) if !id.trim().is_empty() => id.trim().to_string(),
        _ => return Err(ApiError::bad_request("bot_id is required")),
    };
    if let Some(group) = state.storage.get_bot_group(&group_id) {
        if !group.bot_ids.iter().any(|b| b == &bot_id) && group.bot_ids.len() >= GROUP_MAX_BOTS {
            return Err(ApiError::bad_request(format!(
                "a group holds at most {GROUP_MAX_BOTS} bots"
            )));
        }
    }
    match state.storage.add_bot_to_group(&group_id, &bot_id) {
        Ok(group) => Ok(Json(json!({ "ok": true, "group": group }))),
        Err(e) => Err(storage_error(e)),
    }
}

/// `DELETE /api/bot-groups/{id}/bots/{bot_id}` → 200 `{ok: true, group}`.
/// Missing group → 404; bot not a member → 404.
pub async fn remove_bot_from_group(
    State(state): State<AppState>,
    Path((group_id, bot_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    // SUNSET: membership is frozen — a read-only group cannot lose members.
    if groups_read_only() {
        return Err(group_read_only_error());
    }
    match state.storage.remove_bot_from_group(&group_id, &bot_id) {
        Ok(group) => Ok(Json(json!({ "ok": true, "group": group }))),
        Err(e) => Err(storage_error(e)),
    }
}

/// Maximum number of `char`s kept from the reasoning stream
/// (persist-design §3.2: mirror `GroupChatView`'s `.slice(-1500)`).
pub(crate) const THOUGHT_TAIL_CHARS: usize = 1500;
/// Storage cap for persisted narration (persist-design §3.2): keep the
/// head (segments in chronological order), counted in `char`s.
pub(crate) const NARRATION_MAX_CHARS: usize = 8000;

fn tail_chars(s: &str, max: usize) -> String {
    let count = s.chars().count();
    if count <= max {
        s.to_string()
    } else {
        s.chars().skip(count - max).collect()
    }
}

fn head_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        s.chars().take(max).collect()
    }
}

/// Server-side capture of ONE harness turn's trace (persist-design
/// §3.2). Accumulated in the phase forwarder of `run_group_bot_turn`,
/// mirroring `GroupChatView::onStatus` exactly so the persisted trace
/// equals what the user saw live:
///
/// - `plan` (detail = JSON `[{text,status}]`): a parseable snapshot
///   REPLACES the previous one (last wins); a malformed payload keeps
///   the previous snapshot.
/// - `reasoning_token`: appended to `thought`, keeping only the last
///   1500 `char`s.
/// - `token`: appended to the open `segment` buffer.
/// - `segment_end`: seals the open segment — its trimmed text, when
///   non-empty, is appended to `narration` (joined by `"\n\n"`) and
///   the buffer is cleared. A segment still open at turn end is NOT
///   narration: it is the final answer, already persisted as the
///   message `text`.
/// - every other phase is ignored for trace purposes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct BotTurnTrace {
    plan: Vec<GroupPlanStep>,
    thought: String,
    narration: String,
    segment: String,
}

impl BotTurnTrace {
    pub(crate) fn absorb(&mut self, phase: &crate::harness::TurnPhase) {
        match phase.phase.as_str() {
            "plan" => {
                if let Some(detail) = &phase.detail {
                    if let Ok(parsed) = serde_json::from_str::<Vec<GroupPlanStep>>(detail) {
                        self.plan = parsed;
                    }
                }
            }
            "reasoning_token" => {
                if let Some(detail) = &phase.detail {
                    self.thought.push_str(detail);
                    if self.thought.chars().count() > THOUGHT_TAIL_CHARS {
                        self.thought = tail_chars(&self.thought, THOUGHT_TAIL_CHARS);
                    }
                }
            }
            "token" => {
                if let Some(detail) = &phase.detail {
                    self.segment.push_str(detail);
                }
            }
            "segment_end" => {
                let said = self.segment.trim().to_string();
                if !said.is_empty() {
                    if self.narration.is_empty() {
                        self.narration = said;
                    } else {
                        self.narration.push_str("\n\n");
                        self.narration.push_str(&said);
                    }
                }
                self.segment.clear();
            }
            _ => {}
        }
    }

    /// Merge a later turn's trace into this one (chief two-turn rule,
    /// persist-design §3.2/§3.4 #6): `plan` = the later plan when it
    /// is non-empty, else keep the earlier one; `thought` = the
    /// 1500-char tail of the concatenation in chronological order;
    /// `narration` = the non-empty narrations joined by `"\n\n"` in
    /// chronological order. Unsealed segments never enter narration:
    /// the merged trace keeps the later turn's open segment, which
    /// `finish` drops exactly like a single turn's.
    pub(crate) fn merge(&mut self, later: BotTurnTrace) {
        if !later.plan.is_empty() {
            self.plan = later.plan;
        }
        if !later.thought.is_empty() {
            let mut combined = std::mem::take(&mut self.thought);
            combined.push_str(&later.thought);
            self.thought = tail_chars(&combined, THOUGHT_TAIL_CHARS);
        }
        if !later.narration.is_empty() {
            if self.narration.is_empty() {
                self.narration = later.narration;
            } else {
                self.narration.push_str("\n\n");
                self.narration.push_str(&later.narration);
            }
        }
        self.segment = later.segment;
    }

    /// Normalize into the persistable meta (persist-design §3.2):
    /// the still-open segment is dropped, narration is capped at
    /// 8000 `char`s (head kept), empty strings become `None`.
    /// `synthesis`/`dm_id` stay at their defaults — callers set them
    /// for the chief-synthesis and DM-marker flows respectively.
    pub(crate) fn finish(self) -> GroupMessageMeta {
        let narration = head_chars(&self.narration, NARRATION_MAX_CHARS);
        GroupMessageMeta {
            plan: self.plan,
            thought: if self.thought.trim().is_empty() {
                None
            } else {
                Some(self.thought)
            },
            narration: if narration.trim().is_empty() {
                None
            } else {
                Some(narration)
            },
            synthesis: false,
            dm_id: None,
            // Threading is stamped by persist_reply from the turn's
            // THREAD_REPLY_TO scope, never by the trace itself.
            reply_to_id: None,
        }
        .normalized()
    }
}

/// Per-bot provider/model override with exactly the 1:1 semantics (see
/// `run_bot_message_turn` in routes::bots): a bot with its own
/// `provider_id` calls that provider (with its pinned model) instead of
/// the global active one; `None` when the bot has no provider of its own.
fn bot_provider_override(bot: &Bot) -> Option<ProviderOverride> {
    bot.provider_id.as_ref().map(|pid| ProviderOverride {
        provider_id: pid.clone(),
        model: bot.model.clone(),
    })
}

/// Run one harness turn as `bot` inside `group_id`, with an (already
/// augmented) system prompt. Uses the per-bot-per-group session
/// `botmsg_<group>_<bot>` so each bot keeps isolated memory.
///
/// Returns the reply together with the turn's captured trace
/// (persist-design §3.3). The phase channel + forwarder are ALWAYS
/// created — also on the plain-JSON path (`progress` is `None`) —
/// because the forwarder is where the trace accumulator lives: it
/// absorbs every phase into a shared [`BotTurnTrace`] and, only when
/// a live SSE sink exists, also relays the phase into the shared
/// stream tagged with this bot (the group UI renders one streaming
/// bubble per bot from these).
async fn run_group_bot_turn(
    state: &AppState,
    group_id: &str,
    bot: &Bot,
    prompt: String,
    system_prompt: Option<String>,
    tool_index_at: Option<usize>,
    progress: GroupProgress,
    images: &[crate::harness::types::MessageImage],
    mode: Option<&str>,
) -> Result<(String, BotTurnTrace), ApiError> {
    let tools = resolve_bot_context(state, Some(&bot.id), None)?.tools;
    let session_id = format!("botmsg_{group_id}_{}", bot.id);
    state.storage.touch_session(&session_id);
    let trace = Arc::new(std::sync::Mutex::new(BotTurnTrace::default()));
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<crate::harness::TurnPhase>();
    let shared = progress.clone();
    let bot_id = bot.id.clone();
    let bot_name = bot.name.clone();
    let trace_forwarder = trace.clone();
    let forwarder = tokio::spawn(async move {
        while let Some(p) = rx.recv().await {
            if let Ok(mut t) = trace_forwarder.lock() {
                t.absorb(&p);
            }
            if let Some(shared) = &shared {
                let mut obj = serde_json::Map::new();
                obj.insert("phase".to_string(), json!(p.phase));
                if let Some(d) = p.detail {
                    obj.insert("detail".to_string(), json!(d));
                }
                obj.insert("bot_id".to_string(), json!(bot_id));
                obj.insert("bot_name".to_string(), json!(bot_name));
                let _ = shared.send(Value::Object(obj));
            }
        }
    });
    // Park visibility (BITE 1b): while this GROUP turn runs, watch
    // its session's broker pendings — the same live-park signal the
    // turn watchdog freezes on (`pending_session_ids`, detailed
    // form) — and persist ONE transcript notice per park episode, so
    // a turn parked on an approval is visible in the group promptly
    // instead of reading as a hang. Group turns only: this runner is
    // the group path (DM recipient turns use `run_dm_bot_turn` and
    // keep their existing approval surfacing). The monitor never
    // touches the broker or the turn itself; it only observes and
    // records.
    let park_done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let park_monitor = {
        let state = state.clone();
        let group_id = group_id.to_string();
        let bot_name = bot.name.clone();
        let session_id = session_id.clone();
        let done = park_done.clone();
        tokio::spawn(async move {
            let mut tracker = ParkNoticeTracker::default();
            loop {
                let pendings =
                    crate::server::approvals::pending_for_session(&session_id);
                if !pendings.is_empty() {
                    record_park_notices(
                        &state,
                        &group_id,
                        &bot_name,
                        &pendings,
                        &mut tracker,
                    );
                }
                if done.load(std::sync::atomic::Ordering::SeqCst) {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(PARK_NOTICE_POLL_MS))
                    .await;
            }
        })
    };
    let req = TurnRequest {
        prompt,
        strategy: "auto".to_string(),
        session_id,
        system_prompt,
        tool_index_at,
        tools,
        progress: Some(tx),
        provider_override: bot_provider_override(bot),
        mode: mode.map(str::to_string),
        bot_id: Some(bot.id.clone()),
        force_agent: false,
        images: images.to_vec(),
    };
    let reply = state
        .harness
        .run_turn(req)
        .await
        .map(|r| r.reply)
        .map_err(turn_error);
    // Turn over: one final park poll (the loop above runs its check
    // before testing `done`), then the monitor ends — a park still
    // live at turn end is resolved by the wiring layer's turn-end
    // deny, and its notice is already in the transcript.
    park_done.store(true, std::sync::atomic::Ordering::SeqCst);
    let _ = park_monitor.await;
    // The turn's sender dropped with the request, so the forwarder
    // drains and ends — at that point the trace is complete; then
    // mark this bot's bubble complete (a no-op without an SSE sink).
    let _ = forwarder.await;
    emit_group_event(
        &progress,
        json!({ "phase": "bot_done", "bot_id": bot.id, "bot_name": bot.name }),
    );
    let trace = trace.lock().map(|t| t.clone()).unwrap_or_default();
    reply.map(|r| (r, trace))
}

/// Build the member roster text for prompts: one line per bot with its
/// role description, marking the chief.
fn build_roster(state: &AppState, group: &BotGroup, chief_id: &str) -> String {
    group
        .bot_ids
        .iter()
        .filter_map(|id| state.storage.get_bot(id))
        .map(|b| roster_line(&b.id, &b.name, &b.description, b.id == chief_id))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Does the RAW user text carry task intent (produce / deliverable /
/// action request) rather than social conversation? Classified on the
/// raw text BEFORE any group wrapper is added (Phase 1 root cause 2:
/// the only classifier used to see the wrapped boilerplate, so the
/// social framing always won). Reuses the DM machinery —
/// [`crate::wiring::has_action_request`] — so group and DM agree on
/// what a work request looks like.
fn group_task_intent(text: &str) -> bool {
    let lower = text.to_lowercase();
    if crate::wiring::has_action_request(&lower) {
        return true;
    }
    // Group-only work shapes the DM classifier deliberately does not
    // carry (its verb-position discipline is tuned for the 1:1 fast
    // path). Each shape below is an explicit production/research
    // request, checked against the battery's social near-misses:
    // none of them fires on "mọi người thấy …" opinion chat or on an
    // opinion ABOUT a deliverable ("… kế hoạch triển khai này …").
    const EXTRA_PHRASES: &[&str] = &[
        // "Mình cần viết một hàm Python…" (battery (a)): a stated
        // need + production verb is a work order.
        "cần viết", "can viet", "cần làm", "can lam", "cần tạo", "can tao",
        "cần lập", "can lap", "cần tra", "can tra", "cần tìm", "can tim",
        // Explicit research asks (battery (g) near-miss: "tra cứu
        // thời tiết Đà Lạt … rồi lên lịch trình giúp anh" IS work,
        // while merely mentioning the weather in chat is not).
        "tra cứu", "tra cuu",
        // Plan/itinerary creation (battery (j): "lập kế hoạch ra mắt
        // sản phẩm…"; the bare nouns alone stay social, as before).
        "lập kế hoạch", "lap ke hoach", "lập lịch trình", "lap lich trinh",
        "lên lịch trình", "len lich trinh", "lên lịch", "len lich",
        // Consolidation asks (battery (e) turn 2).
        "chốt lại", "chot lai", "kết luận cuối", "ket luan cuoi",
    ];
    if EXTRA_PHRASES.iter().any(|p| lower.contains(p)) {
        return true;
    }
    // Sentence-initial revision imperatives (battery (f) turn 2
    // "đổi cái đó…", (h) turn 3 "thêm xử lý…", (j) "lập kế hoạch…"):
    // the message OPENS with the verb, addressed to the group.
    // Opinion chat opens with the subject ("mọi người thấy…"), never
    // with one of these verbs.
    const INITIAL_VERBS: &[&str] = &[
        "đổi", "doi", "thêm", "them", "thay", "lập", "lap",
    ];
    let first_word = lower
        .split_whitespace()
        .filter(|chunk| !chunk.starts_with('@'))
        .flat_map(|chunk| chunk.split(|c: char| !c.is_alphanumeric()))
        .find(|w| !w.is_empty());
    match first_word {
        Some(w) => INITIAL_VERBS.contains(&w),
        None => false,
    }
}

/// Is this message positively identifiable as conversation / opinion
/// chat (NOT merely "no task marker found")? The chief flow uses
/// this as its no-delegation gate: only a positively-social message
/// is barred from delegating, so a work request the task classifier
/// does not recognise still flows through triage exactly as before.
/// An opinion frame never wins over an explicit work shape — the
/// gate first requires `!group_task_intent`, so the (g) near-miss
/// ("tra cứu thời tiết … rồi lên lịch trình giúp anh") is work even
/// though it shares (g)'s topic and weekend framing.
fn group_social_intent(text: &str) -> bool {
    if group_task_intent(text) {
        return false;
    }
    let lower = text.to_lowercase();
    const OPINION_PHRASES: &[&str] = &[
        "mọi người thấy", "moi nguoi thay",
        "mọi người nghĩ", "moi nguoi nghi",
        "có nên", "co nen",
        "thấy thế nào", "thay the nao",
        "nghĩ thế nào", "nghi the nao",
        "nghĩ sao", "nghi sao", "thấy sao", "thay sao",
    ];
    OPINION_PHRASES.iter().any(|p| lower.contains(p))
}

/// Did the user explicitly ask for a consolidated conclusion
/// ("chốt lại…", "tổng hợp…", "kết luận…")? An explicit ask always
/// earns a chief synthesis, even on a turn that otherwise qualifies
/// as a light follow-up (battery (e) turn 2 must keep working).
fn explicit_synthesis_ask(text: &str) -> bool {
    let lower = text.to_lowercase();
    const PHRASES: &[&str] = &[
        "chốt", "tổng hợp", "kết luận", "tổng kết",
        "chot", "tong hop", "ket luan", "tong ket",
    ];
    PHRASES.iter().any(|p| lower.contains(p))
}

/// The SHAPE of a light follow-up (battery (f)/(h)): a short message
/// that points back at a prior artifact with a demonstrative
/// ("…đó") and asks for a revision of it (đổi / thêm / thay / sửa),
/// without asking for a synthesis. Shape alone is not enough — the
/// chief flow additionally requires the delegated target to be a
/// bot that already authored work in this group (the revision's
/// owner), so a short first-turn task can never be misread as a
/// follow-up to nothing.
fn followup_shape(text: &str) -> bool {
    if text.chars().count() > 90 || explicit_synthesis_ask(text) {
        return false;
    }
    let lower = text.to_lowercase();
    let words: Vec<&str> = lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    const REFERENTS: &[&str] = &["đó", "do", "ấy", "ay"];
    const REVISIONS: &[&str] = &[
        "đổi", "doi", "thêm", "them", "thay", "sửa", "sua",
        "bớt", "bot", "chỉnh", "chinh",
    ];
    words.iter().any(|w| REFERENTS.contains(w))
        && words.iter().any(|w| REVISIONS.contains(w))
}

/// Maximum size (chars) for a fresh ask to count as SMALL (Bite 3).
/// The held-out H1 ask is 110 chars; battery (d)'s explicitly
/// routed, multi-sentence research brief is 236 and stays full.
const FIRST_LIGHT_MAX_CHARS: usize = 160;

/// Explicit SUBSTANTIAL shape markers for a fresh ask (Bite 3): the
/// user is asking for a plan / report / study as the deliverable, a
/// complete or detailed work product, robust handling (errors,
/// cases), a structured breakdown (by week / by chunk / step by
/// step), or a discussion that converges — each is a structural
/// property of the request text, and any one of them vetoes the
/// light first-turn shape no matter how short the message is.
/// Battery (j) ("lập kế hoạch … chia theo tuần") and held-out H3
/// turn 2 ("hàm … hoàn chỉnh có xử lý lỗi … theo từng phần") are
/// pinned by these markers; an enumerated multi-part request
/// (≥ 2 numbered items) is substantial by structure alone.
fn substantial_ask_shape(text: &str) -> bool {
    let lower = text.to_lowercase();
    const MARKERS: &[&str] = &[
        // A plan / study / report IS the deliverable.
        "kế hoạch", "ke hoach", "lộ trình", "lo trinh", "roadmap",
        "báo cáo", "bao cao", "nghiên cứu", "nghien cuu",
        "phân tích", "phan tich", "khảo sát", "khao sat",
        "so sánh", "so sanh",
        // Completeness / depth demanded of the deliverable.
        "hoàn chỉnh", "hoan chinh", "chi tiết", "chi tiet",
        "đầy đủ", "day du", "toàn diện", "toan dien",
        "chuyên sâu", "chuyen sau",
        // Robustness demanded (error / case handling).
        "xử lý lỗi", "xu ly loi", "xử lý trường hợp", "xu ly truong hop",
        "xử lý ngoại lệ", "xu ly ngoai le", "error handling",
        // A structured breakdown is part of the ask.
        "theo từng phần", "theo tung phan", "từng bước", "tung buoc",
        "chia theo", "theo giai đoạn", "theo tung giai doan",
        // A discussion / consensus process is the ask (battery (c)/(e)).
        "trao đổi", "trao doi", "thảo luận", "thao luan",
        "bàn bạc", "ban bac",
    ];
    if MARKERS.iter().any(|p| lower.contains(p)) {
        return true;
    }
    // Enumerated multi-part structure: ≥ 2 numbered items.
    let numbered = text
        .lines()
        .filter(|line| {
            let mut chars = line.trim_start().chars();
            matches!(chars.next(), Some(c) if c.is_ascii_digit())
                && matches!(chars.next(), Some('.') | Some(')'))
        })
        .count();
    numbered >= 2
}

/// The LOOKUP leg of a fresh ask (Bite 3): the message asks the
/// group to SUPPLY a fact from outside the room — which API /
/// library / tool / source to use, what something is, where to get
/// it, an open "whoever knows" call. This is the structural feature
/// that separates held-out H1 ("ai biết API nào thì cung cấp") from
/// battery (a)/(b): a self-contained build or writing ask ("viết
/// một hàm kiểm tra số nguyên tố") needs no fact supplied, carries
/// no lookup leg, and keeps the full work framing — the light shape
/// exists to stop a supplied fact from arriving as a survey.
fn lookup_leg_shape(text: &str) -> bool {
    let lower = text.to_lowercase();
    const MARKERS: &[&str] = &[
        // Open call to the room's knowledge.
        "ai biết", "ai biet",
        // "Which <source>": the thing to use must be identified.
        "api nào", "api nao", "thư viện nào", "thu vien nao",
        "công cụ nào", "cong cu nao", "trang nào", "trang web nào",
        "nguồn nào", "nguon nao", "dịch vụ nào", "dich vu nao",
        "app nào", "ứng dụng nào", "ung dung nao",
        // A fact question: what X is / where to get it.
        "là gì", "la gi", "ở đâu", "o dau",
        // English shapes of the same leg.
        "which api", "which library", "which tool", "what api",
        "any api", "is there an api", "is there a free", "what is",
    ];
    MARKERS.iter().any(|p| lower.contains(p))
}

/// The SHAPE of a small FIRST-TURN ask (Bite 3, held-out H1): short,
/// carrying a lookup leg, with NO substantial marker and no explicit
/// synthesis ask. Deliberately conservative — every guardrail shape
/// stays full: battery (a)/(b) (no lookup leg: self-contained work),
/// battery (j) and held-out H3 (substantial markers), battery (d)
/// (a lookup leg, but a 236-char explicitly-routed brief, over the
/// size cap), held-out H4 (a fix request with no lookup leg).
/// Shape alone decides the FRAMING of a delegated / mentioned turn;
/// unlike the follow-up gate it never skips the chief's closing —
/// that stays governed by the follow-up skip gate and Bite 2's
/// `synthesis_shape`, untouched.
fn first_turn_light_shape(text: &str) -> bool {
    text.chars().count() <= FIRST_LIGHT_MAX_CHARS
        && !explicit_synthesis_ask(text)
        && !substantial_ask_shape(text)
        && lookup_leg_shape(text)
}

/// Which framing a delegated specialist turn runs with. `Work` is
/// the historical work framing; `LightFollowup` is the battery-(f)
/// revision framing (8ad96ed); `LightFirst` is the Bite 3 small
/// fresh-ask framing. The follow-up synthesis-skip gate keys off
/// `LightFollowup` only — a `LightFirst` delegation still receives
/// the chief's closing under the unchanged Bite 2 shape rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TurnFraming {
    Work,
    LightFollowup,
    LightFirst,
}

impl TurnFraming {
    fn rule(self) -> &'static str {
        match self {
            TurnFraming::Work => GROUP_WORK_RULE,
            TurnFraming::LightFollowup => GROUP_LIGHT_RULE,
            TurnFraming::LightFirst => GROUP_FIRST_LIGHT_RULE,
        }
    }
}

/// Minimum size (chars) for a single specialist's sealed answer to
/// count as a SUBSTANTIAL deliverable already on record — the
/// structural signal for the pointer-closing gate below. The
/// reviewer's battery-(a) baseline: Bình's sealed answer was 1,875
/// chars (the actual code) and the chief's "synthesis" re-presented
/// it at 2,136 chars. A short reply (an ack, a one-line slogan) is
/// not a deliverable the user can simply be pointed at, so below
/// this size the chief keeps the full synthesis, which may still
/// need to expand, check coverage and fill gaps itself.
const POINTER_MIN_SPECIALIST_CHARS: usize = 400;

/// Which closing the chief writes after specialists ran (Bite 2,
/// synthesis dedup on FRESH delegations). The follow-up gate
/// (`skip_synthesis` in the chief flow) removes the chief closing
/// entirely for a single LIGHT follow-up; a fresh delegation keeps
/// its chief closing — the protected (a)/(j) shape — but when
/// exactly ONE specialist already delivered a substantial sealed
/// answer, a full "consolidated final answer" can only re-present
/// that deliverable (the measured duplication). In that shape the
/// closing shrinks to a pointer: confirm completion, credit the
/// specialist, name what was delivered, at most one highlight.
/// Multi-contributor turns keep the full synthesis — integrating
/// several contributions is genuine chief work, not an echo — as do
/// failures (the chief must account for them) and explicit
/// chốt/tổng hợp asks (the user asked for the consolidation).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SynthesisShape {
    Full,
    Pointer,
}

fn synthesis_shape(
    specialist_results: &[(String, String)],
    has_failure: bool,
    explicit_ask: bool,
) -> SynthesisShape {
    if specialist_results.len() == 1
        && !has_failure
        && !explicit_ask
        && specialist_results[0].1.chars().count() >= POINTER_MIN_SPECIALIST_CHARS
    {
        SynthesisShape::Pointer
    } else {
        SynthesisShape::Full
    }
}

/// The chief's closing-turn prompt for a given [`SynthesisShape`].
/// Full is the historical consolidated-answer prompt, verbatim.
/// Pointer is a prompt-level discipline, not a post-hoc text
/// filter: the closing turn is told the deliverable is already on
/// record above and is given a hard size bound, so the model never
/// generates the duplicate in the first place (a filter could only
/// truncate a duplicate it had already produced, mid-thought).
fn synthesis_prompt(
    group_name: &str,
    user_text: &str,
    results_text: &str,
    shape: SynthesisShape,
) -> String {
    match shape {
        SynthesisShape::Full => format!(
            "You are the CHIEF OF STAFF of \"{}\". You delegated parts of the user's request to specialists and now have their results.\n\nUSER REQUEST:\n{}\n\nSPECIALIST RESULTS:\n{}\n\nWrite ONE consolidated final answer for the user, in your own words: merge the results, resolve conflicts, keep it concise and in character. Credit the specialists by name for their parts — it should read like a team wrapping up together. NEVER copy raw data from the results (no JSON, search dumps, logs or file contents): distill the facts that matter. Do not mention handoffs or internal routing. COVERAGE CHECK: before writing, go through the USER REQUEST part by part and confirm each part is covered by a specialist result above. If a part is missing, research and answer it YOURSELF with your tools during this turn and include it — never write that a part is still pending, being collected, or will be updated later: this synthesis is the final answer, there is no later turn.",
            group_name, user_text, results_text
        ),
        SynthesisShape::Pointer => format!(
            "You are the CHIEF OF STAFF of \"{}\". You delegated the user's request to ONE specialist, whose sealed answer below is already the complete deliverable, posted in this group thread directly above your closing.\n\nUSER REQUEST:\n{}\n\nSPECIALIST RESULT (already delivered — do NOT repeat it):\n{}\n\nWrite a SHORT POINTER CLOSING only — at most 2 short sentences and 350 characters in total. Confirm that the work is done, credit the specialist by name, name what was delivered (and where, if the result says where), and add at most ONE brief highlight. Do NOT re-present the deliverable: no code, no lists re-listing its content, no re-explanation, no summary that restates its substance — the user can read it directly above. Do not mention handoffs or internal routing.",
            group_name, user_text, results_text
        ),
    }
}

/// A handoff marker whose target is not on the roster is stripped
/// from the persisted reply (see `strip_handoff_lines`) and never
/// executed — but the drop must not be silent: log it server-side
/// with the roster it failed against, so a misspelled/folded name is
/// diagnosable from the server log instead of vanishing.
fn log_unresolved_handoff(target: &str, roster: &[(String, String)]) {
    eprintln!(
        "[boom-core] group handoff unresolved: '@{target}' is not on the group roster ({}) — directive stripped, not executed",
        roster
            .iter()
            .map(|(_, n)| format!("@{n}"))
            .collect::<Vec<_>>()
            .join(", ")
    );
}

/// How many persisted group messages the per-turn history block
/// carries — the same 20-message window the 1:1 route uses
/// (`build_history_block(&history, 20)` in routes::bots).
const GROUP_HISTORY_LIMIT: usize = 20;

/// How many of the NEWEST window messages ride verbatim (each still
/// capped at 2000 chars). The older window members are condensed to
/// one-line digests ([`GROUP_HISTORY_DIGEST_CHARS`]) — context diet:
/// at the old all-verbatim rendering a full window cost ~40k chars
/// (~10k tokens) in EVERY group turn's prompt; the digest rendering
/// keeps speaker + gist (mentions and topics live at the head of a
/// message) at roughly a tenth of that, while the working end of
/// the conversation — the newest messages, the current task's
/// context — stays word-for-word. Nothing is dropped from the
/// window; older lines are shortened, never removed.
const GROUP_HISTORY_VERBATIM_RECENT: usize = 8;

/// Characters of an older message kept in its digest line:
/// whitespace collapsed to a single line, head only — the same
/// head-snippet convention as stale-tool-output compaction.
const GROUP_HISTORY_DIGEST_CHARS: usize = 160;

/// One-line digest of an older group message: `{speaker}: {head}…`.
fn group_history_digest_line(speaker: &str, text: &str) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let head: String = collapsed.chars().take(GROUP_HISTORY_DIGEST_CHARS).collect();
    if collapsed.chars().count() > GROUP_HISTORY_DIGEST_CHARS {
        format!("{speaker}: {head}…")
    } else {
        format!("{speaker}: {head}")
    }
}

/// Format the recent-conversation block for a group turn from the
/// PERSISTED group log (Phase 1 root cause 3: group turns used to be
/// stateless — turn 2's prompt contained literally nothing of turn 1,
/// even though the log had stored it correctly).
///
/// Dedupe choice: the dispatch's incoming message IS already in the
/// log when the flows run (the route persists it before dispatching),
/// so it is excluded by id — it reaches the model exactly once, in
/// the turn's own wrapper. The block is rebuilt at every bot turn, so
/// a later bot in the same dispatch DOES see earlier bots' replies
/// from this dispatch (persisted by then), plus all prior turns.
/// DM transcript markers, park notices and empty texts are skipped.
/// Rendering is windowed (see [`GROUP_HISTORY_VERBATIM_RECENT`]):
/// the newest messages ride verbatim at the 2000-char cap the 1:1
/// history block uses; older window members are one-line digests.
/// Past the window limit the window is ANCHORED (see
/// `routes::bots::history_window`): start and digest horizon move
/// in epochs, so a message's rendered form is frozen while it stays
/// in the window and the block grows append-only within an epoch —
/// the property provider prefix caches need to reuse it across
/// turns.
fn format_group_history_block(
    messages: &[BotGroupMessage],
    exclude_id: Option<&str>,
) -> String {
    let kept: Vec<&BotGroupMessage> = messages
        .iter()
        .filter(|m| Some(m.id.as_str()) != exclude_id)
        // Coordination rows are transcript furniture, not conversation
        // for the model: DM markers and park notices stay out.
        .filter(|m| m.bot_id != DM_TRANSCRIPT_MARKER && m.bot_id != PARK_TRANSCRIPT_MARKER)
        .filter(|m| !m.text.trim().is_empty())
        .collect();
    // Anchored window over the kept log (see
    // `routes::bots::history_window`): past GROUP_HISTORY_LIMIT the
    // window start and the digest horizon advance in epochs instead
    // of sliding every turn, so within an epoch the block is
    // byte-append-only and provider prefix caches can reuse it
    // across the turns of a dispatch instead of re-billing it whole
    // for every bot.
    let (win_start, horizon) = super::bots::history_window(
        kept.len(),
        GROUP_HISTORY_LIMIT,
        GROUP_HISTORY_VERBATIM_RECENT,
    );
    let recent: Vec<&&BotGroupMessage> = kept[win_start..].iter().collect();
    if recent.is_empty() {
        return String::new();
    }
    let mut out = String::from(
        "Recent conversation in this group — requests not yet completed are still open work:\n",
    );
    // Window layout: older members as one-line digests, the newest
    // GROUP_HISTORY_VERBATIM_RECENT verbatim (see the constants).
    let digest_count = horizon - win_start;
    if digest_count > 0 {
        out.push_str("(older messages are condensed to one line each)\n");
    }
    for (i, m) in recent.iter().enumerate() {
        // User rows persist with an empty bot_id (the sender is the
        // human); bot rows label by the speaking bot's name.
        let speaker = if m.bot_id.is_empty() {
            "User"
        } else {
            m.bot_name.as_str()
        };
        if i < digest_count {
            out.push_str(&group_history_digest_line(speaker, &m.text));
            out.push('\n');
        } else {
            let content: String = m.text.chars().take(2000).collect();
            out.push_str(&format!("{speaker}: {content}\n"));
        }
    }
    out.push_str("\n---\n\n");
    out
}

/// How many of a bot's own completed DM results its group context
/// prefix carries (see [`dm_results_block`]).
const DM_RESULTS_IN_CONTEXT: usize = 3;
/// How far back (seconds) a completed DM result still rides the
/// sender's group context: a result is integration material for the
/// work that prompted it, not permanent memory.
const DM_RESULTS_WINDOW_SECS: i64 = 24 * 60 * 60;

/// The sender-side delivery of bot-to-bot DM results in a group.
///
/// A synchronous DM returns its reply inside the sender's turn —
/// but an ASYNC DM (fire-and-forget) completes after that turn has
/// ended, and a sync DM whose reply lands after the sender stopped
/// waiting (caller drop, boundary race) has the same shape: the
/// result exists (the DM record, the enriched transcript marker) yet
/// no bot ever sees it, so the delegation's product silently never
/// reaches the bot that asked for it. In an async model the reply
/// has to land somewhere the sender will see it; that is this
/// block: the results of DMs THIS bot sent in THIS group,
/// rendered into ITS OWN context prefix on its next group turn —
/// never into other members' context (a DM stays between the pair;
/// the shared history block keeps excluding coordination rows
/// exactly as before) and never the failure reason (same rule as
/// the transcript segment). Only terminal outcomes ride: a pending
/// DM has no result to deliver.
fn dm_results_block(dms: &[BotDM], bot_id: &str, now: i64) -> String {
    dm_results_block_with_header(
        dms,
        bot_id,
        now,
        "Results of your recent bot-to-bot DMs in this group (already delivered — \
         background for this turn, not new requests):\n",
    )
}

/// The sender-side DM results block for a bot's 1:1 turns (Primary
/// Bot design §3.5/Q6): the same delivery as [`dm_results_block`],
/// fed by the bot's GLOBAL DMs (every DM it sent outside a group —
/// from a 1:1 chat, a channel turn, a routine, or toward an
/// out-of-group bot) instead of one group's DMs. Until this existed,
/// an async or late global DM result was stored yet never shown to
/// the sender again — the 1:1 conversation had no equivalent of the
/// group prefix. Serves every bot that cold-DMs, not only the
/// primary. Empty when the bot has no recent terminal global DM.
pub(crate) fn global_dm_results_block(state: &AppState, bot_id: &str) -> String {
    let dms = state.storage.list_global_dms();
    dm_results_block_with_header(
        &dms,
        bot_id,
        crate::server::state::now_epoch(),
        "Results of your recent bot-to-bot DMs outside groups (already delivered — \
         background for this turn, not new requests):\n",
    )
}

/// Shared renderer behind [`dm_results_block`] and
/// [`global_dm_results_block`]: the sender's own terminal DM
/// outcomes, newest [`DM_RESULTS_IN_CONTEXT`] within the window,
/// under a caller-supplied header (the group text is a shipped
/// behavior and stays byte-identical).
fn dm_results_block_with_header(dms: &[BotDM], bot_id: &str, now: i64, header: &str) -> String {
    let mut mine: Vec<&BotDM> = dms
        .iter()
        .filter(|d| d.from_bot_id == bot_id)
        // Blocked rows are refusal records, not results: the sender
        // already got the shield's refusal inside its own turn, and
        // the recipient never saw the DM — nothing to report back.
        .filter(|d| !matches!(d.status, DmStatus::Pending | DmStatus::Blocked))
        .filter(|d| now.saturating_sub(d.created_at) <= DM_RESULTS_WINDOW_SECS)
        .collect();
    if mine.len() > DM_RESULTS_IN_CONTEXT {
        mine = mine.split_off(mine.len() - DM_RESULTS_IN_CONTEXT);
    }
    if mine.is_empty() {
        return String::new();
    }
    let mut out = String::from(header);
    for d in mine {
        match d.status {
            DmStatus::Replied => {
                match d.reply.as_deref().map(str::trim).filter(|r| !r.is_empty()) {
                    Some(reply) => out.push_str(&format!(
                        "- {} replied to you: {}\n",
                        d.to_bot_name,
                        dm_reply_excerpt(reply)
                    )),
                    None => out.push_str(&format!(
                        "- {} replied to you with no content — no result.\n",
                        d.to_bot_name
                    )),
                }
            }
            DmStatus::Timeout => out.push_str(&format!(
                "- {} gave you no result (timed out).\n",
                d.to_bot_name
            )),
            DmStatus::Failed => out.push_str(&format!(
                "- {} gave you no result (failed).\n",
                d.to_bot_name
            )),
            DmStatus::Pending | DmStatus::Blocked => {}
        }
    }
    out.push_str("\n---\n\n");
    out
}

/// The context prefix prepended to a group turn's prompt: the
/// recent-conversation history block first (the cache-stable part),
/// then the results of the bot's own recent bot-to-bot DMs in this
/// group ([`dm_results_block`] — how async and late DM results reach
/// the bot that asked for it), then the acting bot's still-open plan
/// for its per-group session (the same `open_plan_block` helper the
/// 1:1 route uses — group turns run under session
/// `botmsg_<group>_<bot>`, and `update_plan` persists against the
/// turn's session, so a plan opened in an earlier group turn
/// re-opens here). Empty when none exist.
fn group_context_prefix(
    state: &AppState,
    group_id: &str,
    bot_id: &str,
    exclude_id: Option<&str>,
) -> String {
    let session_id = format!("botmsg_{group_id}_{bot_id}");
    let plan_block = crate::tools::plan::open_plan_block(&session_id);
    let dms = state.storage.list_bot_dms(group_id);
    let dm_block = dm_results_block(&dms, bot_id, crate::server::state::now_epoch());
    let messages = state.storage.list_bot_group_messages(group_id);
    // Cache seating (2026-11-15): history first — it is the anchored,
    // append-only block a prefix cache can reuse; the DM-results
    // block (changes when a DM lands) and the plan block (changes as
    // steps check off) trail it, so their churn cannot invalidate
    // the history prefix on implicit-cache routes.
    format!(
        "{}{}{}",
        format_group_history_block(&messages, exclude_id),
        dm_block,
        plan_block
    )
}

tokio::task_local! {
    /// Threading scope for one group dispatch: the id of the incoming
    /// message when that message was itself a threaded reply. Bot
    /// replies persisted inside the scope belong to the same thread —
    /// `persist_reply` stamps them with it as their `reply_to_id`.
    static THREAD_REPLY_TO: String;
}

/// Persist a bot reply to the group's log and return its JSON shape.
///
/// `meta` is the reply turn's real captured trace (persist-design
/// §3.4) — callers pass `trace.finish()` (the chief-synthesis caller
/// additionally sets `synthesis` on the merged meta).
fn persist_reply(
    state: &AppState,
    group_id: &str,
    bot: &Bot,
    text: &str,
    meta: GroupMessageMeta,
) -> Result<Value, ApiError> {
    let mut meta = meta;
    // Phase 1 root cause 4 (2026-11-03): a SEALED group message must
    // carry the final answer only — never the raw reasoning tail. The
    // reasoning stream is the model's private narration (it even
    // restates its own instructions), and the desktop renders a
    // persisted `thought` in italics above the reply, where it reads
    // as a leaked meta line. The trace still captures reasoning for
    // the LIVE stream (SSE phases are forwarded untouched by
    // `run_group_bot_turn`'s forwarder); only the persisted meta —
    // and therefore every client read of the sealed message — drops
    // it here, at the single persist seam every group reply funnels
    // through. Plan and narration persist as before.
    meta.thought = None;
    if meta.reply_to_id.is_none() {
        if let Ok(id) = THREAD_REPLY_TO.try_with(|v| v.clone()) {
            meta.reply_to_id = Some(id);
        }
    }
    // A turn the user stopped before the bot produced anything must
    // not leave a phantom empty message in the group.
    if text.trim().is_empty() && crate::harness::cancel::is_cancelled() {
        return Ok(json!({
            "bot_id": bot.id,
            "bot_name": bot.name,
            "reply": "",
            "cancelled": true,
        }));
    }
    // Group chat shows conversation, never raw tool output: strip any
    // JSON dump the turn pasted before it reaches the thread (and the
    // chief's synthesis input, which reads this same reply).
    let cleaned = sanitize_group_text(text);
    // Secret-egress GĐ1 (audit F2): EVERY bot reply to the group
    // funnels through this persist step — fan-out, mention and chief
    // replies directly, specialist replies via `invoke_handoff` — so
    // the shield scan sits here, with the exact channel-reply
    // semantics (audit E1): a known-value hit is neither persisted
    // nor returned; the fixed withheld notice takes its place (and
    // is what the chief's synthesis reads for a specialist reply),
    // the interception is audited with the store label only, and
    // the dispatch completes normally. The session id matches the
    // replying bot's per-group session (`run_group_bot_turn`).
    let session_id = format!("botmsg_{group_id}_{}", bot.id);
    let shielded = crate::server::channel_runner::shield_group_reply(
        &cleaned,
        &bot.id,
        &session_id,
    );
    let text = shielded.as_str();
    // Keep the persisted row: its id / reply_to_id / created_at ride
    // the reply JSON so clients can address the message (reactions,
    // threading) without refetching the group log (A4-H3 root cause —
    // this used to discard the row and return id-less replies).
    let msg = state
        .storage
        .add_bot_group_message(group_id, &bot.id, &bot.name, text, &meta)
        .map_err(storage_error)?;
    Ok(json!({
        "bot_id": bot.id,
        "bot_name": bot.name,
        "reply": text,
        "id": msg.id,
        "reply_to_id": msg.reply_to_id,
        "created_at": msg.created_at,
    }))
}

/// Run one harness turn as `bot` with an explicit session id, with an
/// (already augmented) system prompt. Used for DM recipient turns where the
/// session is `botmsg_<group>_<bot>` (group DM) or `botmsg_dm_<bot>`
/// (global DM) — each bot keeps isolated memory per conversation.
async fn run_dm_bot_turn(
    state: &AppState,
    session_id: &str,
    bot: &Bot,
    prompt: String,
    system_prompt: Option<String>,
    tool_index_at: Option<usize>,
) -> Result<String, ApiError> {
    let tools = resolve_bot_context(state, Some(&bot.id), None)?.tools;
    state.storage.touch_session(session_id);
    let req = TurnRequest {
        prompt,
        strategy: "auto".to_string(),
        session_id: session_id.to_string(),
        system_prompt,
        tool_index_at,
        tools,
        progress: None,
        provider_override: bot_provider_override(bot),
        // A DM turn is an internal sub-turn of another bot's turn, not a
        // user composer turn — it keeps mode None (auto) instead of
        // inheriting any mode the outer group message carried.
        mode: None,
        bot_id: Some(bot.id.clone()),
        force_agent: false,
        images: Vec::new(),
    };
    let result = state.harness.run_turn(req).await.map_err(turn_error)?;
    dm_reply_or_failure(&result).map_err(|msg| {
        ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, msg)
    })
}

/// Result gate for a DM recipient's turn: the harness reports a
/// turn that stopped WITHOUT completing (watchdog cut, budget /
/// max-turns abort, cancellation) in the result's `errors` map
/// while still carrying a reply string — the truthful-abort text.
/// That text is not a DM result: handing it to the sender as a
/// reply would let `run_prepared_dm` resolve the DM `Replied`
/// and the sender (and later the DM-results context block) would
/// treat unfinished work as delivered. Only a turn with no such
/// marker yields its reply; anything marked resolves the DM as
/// failed instead.
fn dm_reply_or_failure(
    result: &crate::server::state::TurnResult,
) -> Result<String, String> {
    for key in ["watchdog", "unsuccessful", "cancelled"] {
        if let Some(reason) = result.errors.get(key) {
            let reason = reason.as_str().unwrap_or("turn did not complete");
            return Err(format!(
                "the DM recipient's turn did not complete ({reason})"
            ));
        }
    }
    Ok(result.reply.clone())
}

/// `DmExecutor` implementation: resolves the target, validates the DM
/// (depth / ping-pong / specificity), persists the DM row, runs the
/// recipient's turn with the strict DM prompt, and stores the outcome.
///
/// Multi-group scoping:
/// - The target is resolved against ALL bots (DMs are bot-to-bot, not
///   group-bound).
/// - When the recipient shares the initiating group, the DM is a *group
///   DM*: `group_id` is set, the handoff is logged to that group's
///   transcript (visible by design), and the recipient gets group context.
/// - Otherwise it's a *global DM*: `group_id` is `None`, no transcript
///   logging — it surfaces in the DM inbox only.
///
/// The recipient's turn runs inside a nested `DM_CONTEXT` (depth+1,
/// extended chain) so chained DMs keep working — until the depth cap.
struct GroupDmExecutor {
    state: AppState,
}

/// Marker `bot_id` for DM handoff events in the group transcript.
/// The frontend renders these collapsed ("🤖 A ↔ B đang phối hợp...").
pub const DM_TRANSCRIPT_MARKER: &str = "__dm__";

/// Marker `bot_id` for broker-park notices in the group transcript
/// (group-parity BITE 1b) — the park counterpart of
/// [`DM_TRANSCRIPT_MARKER`]: a coordination-style row, persisted
/// through the same `add_bot_group_message` path as every other
/// group record, stating that a member's turn is paused on a broker
/// approval. Without it a parked group turn is indistinguishable
/// from a hang in the group: the approval card lives on the 1:1 /
/// API surface, while the group itself shows silence for the whole
/// broker park (up to the 900 s broker timeout — held-out H1).
pub const PARK_TRANSCRIPT_MARKER: &str = "__park__";

/// How often a running group turn polls the broker for a park of
/// its own session. A park entry lands within one interval of the
/// park beginning — prompt against the 600 s client window and the
/// 900 s broker timeout it makes visible.
const PARK_NOTICE_POLL_MS: u64 = 200;

/// One group turn's park-notice dedup state: the broker request ids
/// this turn has already announced. A park EPISODE is one pending
/// request — re-polls of the same live pending must not spam the
/// transcript, while a later, distinct park of the same turn (a new
/// request id) earns its own entry.
#[derive(Default)]
struct ParkNoticeTracker {
    seen: std::collections::HashSet<String>,
}

impl ParkNoticeTracker {
    /// The pendings in `pendings` this tracker has never seen, in
    /// broker order; each returned pending is recorded as seen, so
    /// observing the same live park again yields nothing.
    fn observe(
        &mut self,
        pendings: &[crate::server::approvals::BrokerPendingInfo],
    ) -> Vec<crate::server::approvals::BrokerPendingInfo> {
        let mut fresh = Vec::new();
        for p in pendings {
            if self.seen.insert(p.id.clone()) {
                fresh.push(p.clone());
            }
        }
        fresh
    }
}

/// The persisted text of one park notice. The `[park:<id>]` prefix
/// mirrors the `[dm:<id>]` convention of DM markers: it carries the
/// broker request id in the record itself, so the entry is traceable
/// to the exact pending it announced. The body names the waiting
/// bot, the brokered CLASS it waits on (never the call's summary or
/// args), and that its turn is paused pending approval.
fn park_notice_text(
    bot_name: &str,
    pending: &crate::server::approvals::BrokerPendingInfo,
) -> String {
    format!(
        "[park:{}] ⏸ {bot_name} is waiting for approval ({}) — turn paused pending approval.",
        pending.id, pending.class
    )
}

/// Persist one park notice per NEW park episode in `pendings`
/// (dedup via `tracker`) and return how many entries were written.
/// This is the park-detection seam: the live monitor in
/// `run_group_bot_turn` feeds it the session's live broker pendings
/// ([`crate::server::approvals::pending_for_session`] — the detailed
/// form of the watchdog's park signal) on every poll.
fn record_park_notices(
    state: &AppState,
    group_id: &str,
    bot_name: &str,
    pendings: &[crate::server::approvals::BrokerPendingInfo],
    tracker: &mut ParkNoticeTracker,
) -> usize {
    let mut written = 0;
    for pending in tracker.observe(pendings) {
        let text = park_notice_text(bot_name, &pending);
        let meta = GroupMessageMeta::default();
        if state
            .storage
            .add_bot_group_message(
                group_id,
                PARK_TRANSCRIPT_MARKER,
                &format!("⏸ {bot_name}"),
                &text,
                &meta,
            )
            .is_ok()
        {
            written += 1;
        }
    }
    written
}

/// Max characters of a DM reply rendered into the group coordination
/// entry (group-parity BITE 4). A reply at or under the bound lands
/// verbatim; a longer one lands as a verbatim excerpt of this length
/// plus an explicit truncation note (never a paraphrase — the full
/// reply stays one click away in the DM record the marker links to).
pub const DM_RESULT_MAX_CHARS: usize = 800;

/// Opener of the result segment appended to a `__dm__` marker when
/// its exchange completes. Doubles as the dedup key: a marker already
/// carrying a result segment is never enriched twice, so duplicate
/// completion events for one DM (sync resolve racing the async
/// timeout, re-deliveries) cannot produce a second result — and the
/// enrichment is an in-place rewrite, so they cannot produce a
/// second ENTRY either. One trace per exchange, total.
const DM_RESULT_SEGMENT_OPENER: &str = " ⮕ ";

/// The result segment of one completed DM exchange, appended to the
/// exchange's EXISTING `__dm__` marker text (which already carries
/// the `[dm:<id>]` link and the task preview; the marker's
/// `bot_name` carries the "From → To" route — the segment repeats
/// both names so the persisted text alone states who asked whom and
/// what came back).
///
/// Reply-shaped, never paraphrased: a `replied` exchange renders the
/// reply itself (verbatim up to [`DM_RESULT_MAX_CHARS`], excerpt +
/// truncation note beyond it). An exchange that produced NO result
/// still gets a segment — `failed`, `timeout`, or a replied-but-empty
/// turn — stating plainly that there was no result: a pull-in that
/// silently died is exactly the invisible failure this entry exists
/// to kill, and because the segment rides the marker the group
/// already shows, it costs no extra transcript noise. The failure
/// REASON is not rendered (it is an internal error string; it stays
/// in the DM record where the card's detail view already shows it).
/// A DM reply bounded for rendering outside the DM record itself:
/// verbatim up to [`DM_RESULT_MAX_CHARS`], beyond it a verbatim
/// excerpt of exactly that length plus an explicit truncation note
/// (never a paraphrase — the full reply stays in the DM record).
fn dm_reply_excerpt(reply: &str) -> String {
    if reply.chars().count() <= DM_RESULT_MAX_CHARS {
        reply.to_string()
    } else {
        let excerpt: String = reply.chars().take(DM_RESULT_MAX_CHARS).collect();
        format!("{excerpt}…[truncated — full reply in the DM record]")
    }
}

fn dm_coordination_segment(
    from_bot_name: &str,
    to_bot_name: &str,
    status: &DmStatus,
    reply: Option<&str>,
) -> String {
    match status {
        DmStatus::Replied => match reply.map(str::trim).filter(|r| !r.is_empty()) {
            Some(reply) => format!(
                "{DM_RESULT_SEGMENT_OPENER}{to_bot_name} replied to {from_bot_name}: {}",
                dm_reply_excerpt(reply)
            ),
            None => format!(
                "{DM_RESULT_SEGMENT_OPENER}{to_bot_name} replied to {from_bot_name} with no content — no result."
            ),
        },
        DmStatus::Timeout => format!(
            "{DM_RESULT_SEGMENT_OPENER}{to_bot_name} gave {from_bot_name} no result (timed out)."
        ),
        DmStatus::Failed => format!(
            "{DM_RESULT_SEGMENT_OPENER}{to_bot_name} gave {from_bot_name} no result (failed)."
        ),
        // A pending DM has not completed: no segment. Callers only
        // record terminal outcomes; this arm keeps the builder total.
        DmStatus::Pending => String::new(),
        // A blocked DM never ran — it is a cold-DM refusal record,
        // and cold DMs have no group marker to enrich. No segment.
        DmStatus::Blocked => String::new(),
    }
}

/// Record the outcome of ONE completed group DM exchange on its
/// existing `__dm__` transcript marker: enrich that marker's text
/// with [`dm_coordination_segment`] and return `true` when a marker
/// was enriched. This is the DM-completion seam — every executor
/// completion path (`run_prepared_dm` replied/failed, the async
/// timeout branch) feeds it the DM's terminal status + reply.
///
/// Dedup: keyed on the DM record id, like the park tracker is keyed
/// on broker request id — the marker is found by its persisted
/// `dm_id`, and a marker already carrying a result segment is left
/// untouched, so duplicate completion events for the same DM write
/// nothing. Group-less DMs (`group_id` = `None`) have no group
/// record and get no entry; a group DM whose marker is missing
/// (its prepare-time write failed) likewise writes nothing rather
/// than inventing a second trace row.
fn record_dm_coordination(
    state: &AppState,
    group_id: Option<&str>,
    dm_id: &str,
    from_bot_name: &str,
    to_bot_name: &str,
    status: &DmStatus,
    reply: Option<&str>,
) -> bool {
    let Some(gid) = group_id else {
        return false;
    };
    if matches!(status, DmStatus::Pending) {
        return false;
    }
    let messages = state.storage.list_bot_group_messages(gid);
    let Some(marker) = messages
        .iter()
        .find(|m| m.bot_id == DM_TRANSCRIPT_MARKER && m.dm_id.as_deref() == Some(dm_id))
    else {
        return false;
    };
    if marker.text.contains(DM_RESULT_SEGMENT_OPENER) {
        return false;
    }
    let new_text = format!(
        "{}{}",
        marker.text,
        dm_coordination_segment(from_bot_name, to_bot_name, status, reply)
    );
    state
        .storage
        .update_dm_marker_text(gid, dm_id, &new_text)
        .unwrap_or(false)
}

/// Opener of the ack segment appended to a `__dm__` marker when the
/// recipient takes up the assignment. Doubles as its dedup key,
/// exactly like [`DM_RESULT_SEGMENT_OPENER`] for the result segment:
/// a marker already carrying an ack segment is never enriched
/// twice. The durable dedup is the DM row's `ack_text` claim (see
/// [`record_dm_ack`]); this is the transcript-layer mirror of it.
const DM_ACK_SEGMENT_OPENER: &str = " ✓ ";

/// Record the recipient's assignment acknowledgement for one DM —
/// the take-up seam, called at the START of `run_prepared_dm` (the
/// moment the recipient's turn actually begins), never from
/// `prepare_dm`: an assignment merely persisted / queued is not yet
/// taken up, and a queued-but-never-started DM must not claim an
/// ack. `prepared.ack_text` is `None` for non-work assignments
/// (chatter, automated noise — see
/// [`is_acknowledgeable_assignment`]), which are never acked.
///
/// The ack lives on the EXISTING DM rails and nowhere else:
/// - it is a field on the DM row itself (the DM inbox the owner and
///   the sender already read), claimed atomically first-writer-wins
///   via `record_bot_dm_ack` — durable in SQLite, so a restart or a
///   re-delivered assignment can never produce a second ack;
/// - for a group DM it is ALSO mirrored onto the exchange's
///   existing `__dm__` transcript marker (in place, like the result
///   segment — no second transcript row);
/// - it creates NO new DM row and never passes through `dm_bot`,
///   so it cannot count against the cold-DM daily caps (the caps
///   count DM rows) and cannot be used to burn a teammate's budget;
/// - the kill switch is re-checked here: if the owner has turned
///   bot messaging off since the DM was prepared, no ack is posted;
/// - the ack text passes the send-side secret shield first: on a
///   hit the ack is skipped entirely (fail closed — the assignment
///   itself still runs; only the confirmation is withheld).
fn record_dm_ack(state: &AppState, prepared: &PreparedDm) {
    let Some(ack_text) = prepared.ack_text.as_deref() else {
        return;
    };
    if !state.storage.messaging_between_bots() {
        return;
    }
    if crate::server::channel_runner::shield_dm_send(
        ack_text,
        &prepared.to_bot.id,
        &prepared.session_id,
    )
    .is_err()
    {
        return;
    }
    let claimed = state.storage.record_bot_dm_ack(
        &prepared.dm_id,
        ack_text,
        crate::server::state::now_epoch(),
    );
    if !matches!(claimed, Ok(true)) {
        // Already acked (re-delivery / restart) or a backend without
        // persisted DMs: the first ack stands, nothing more to do.
        return;
    }
    if let Some(gid) = prepared.dm_group_id.as_deref() {
        let messages = state.storage.list_bot_group_messages(gid);
        if let Some(marker) = messages
            .iter()
            .find(|m| m.bot_id == DM_TRANSCRIPT_MARKER && m.dm_id.as_deref() == Some(&prepared.dm_id))
        {
            if !marker.text.contains(DM_ACK_SEGMENT_OPENER) {
                let new_text = format!("{}{DM_ACK_SEGMENT_OPENER}{ack_text}", marker.text);
                let _ = state
                    .storage
                    .update_dm_marker_text(gid, &prepared.dm_id, &new_text);
            }
        }
    }
}

/// A DM that passed every guard and is persisted as pending: the row,
/// the recipient, and everything needed to run the recipient's turn.
/// Shared by the synchronous path (run it now, return the reply) and
/// the asynchronous path (spawn it, reply lands in the DM thread).
struct PreparedDm {
    dm_id: String,
    from_bot_name: String,
    to_bot: Bot,
    to_bot_name: String,
    prompt: String,
    dm_system: String,
    /// The recipient's one-time ack text for this assignment,
    /// computed at prepare time (see [`dm_ack_text`]); `None` when
    /// the assignment is not acknowledgeable (chatter / automated
    /// noise). Posted by [`record_dm_ack`] when the recipient's
    /// turn actually starts — preparation alone never acks.
    ack_text: Option<String>,
    /// Stable-region end of the recipient's base prompt (the
    /// ToolDeck index seat) — the DM system appends after the base,
    /// so the offset carries over unchanged.
    tool_index_at: Option<usize>,
    session_id: String,
    nested_ctx: DmContext,
    dm_group_id: Option<String>,
    /// The work contract bound to this DM, when the sender
    /// attached one: the recipient works under the contract's
    /// fixed procedure frame and its result is machine-verified
    /// before the DM resolves (see `run_contracted_dm`).
    contract: Option<WorkContract>,
    /// The group dispatch (`turn_id`) this DM was created under,
    /// when the sender's turn belonged to one (parallel-chat §2.7).
    /// The detached recipient worker re-installs it as its
    /// turn-meta so DMs the recipient creates in turn attribute to
    /// the SAME dispatch, not to whichever dispatch happens to be
    /// running when they land.
    origin_turn_id: Option<String>,
}

impl GroupDmExecutor {
    /// Steps 0–6 of a DM: kill switch, resolve, validate, persist the
    /// pending row, transcript marker, build the recipient's turn.
    async fn prepare_dm(
        &self,
        ctx: &DmContext,
        to_bot_name: &str,
        task: &str,
        context: &str,
    ) -> Result<PreparedDm, String> {
        // Work-contract draft, when the dm_bot call carried one
        // (scoped by the tool around this call; absent on every
        // other DM path). It binds only after every guard below
        // has passed — the contract wraps the assignment the
        // guards admit, it never replaces or weakens a guard.
        let contract_draft = work_contract::scoped_contract_arg();
        // 0. Admin kill switch: "Messaging Between Bots" (default ON).
        if !self.state.storage.messaging_between_bots() {
            return Err(
                "Bot-to-bot messaging is disabled by the admin \
                 (\"Messaging Between Bots\" is OFF). Do the task yourself."
                    .to_string(),
            );
        }

        // 1. Resolve the target against ALL bots (DMs are not group-bound).
        let all_bots = self.state.storage.list_bots();
        let global_roster: Vec<(String, String)> = all_bots
            .iter()
            .map(|b| (b.id.clone(), b.name.clone()))
            .collect();
        let to_bot_id = resolve_handoff_target_for_actor(
            to_bot_name,
            &global_roster,
            Some(&ctx.from_bot_id),
        )
        .ok_or_else(|| {
            format!(
                "Unknown bot '@{to_bot_name}'. Available bots: {}",
                global_roster
                    .iter()
                    .map(|(_, n)| format!("@{n}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })?;
        let to_bot = self
            .state
            .storage
            .get_bot(&to_bot_id)
            .ok_or_else(|| format!("bot '{to_bot_id}' does not exist"))?;
        let to_bot_name_real = to_bot.name.clone();

        // 2. Validate (depth, ping-pong, self-DM, specificity, context cap).
        let context_capped =
            validate_dm_request(ctx, &to_bot_id, task, context).map_err(|e| e.to_string())?;

        // 2.5. Cold-initiation guards. A DM opened from a non-group
        //      turn wakes a bot with no owner watching, so before
        //      anything is persisted: (a) the outgoing task+context
        //      pass the send-side secret shield — a hit refuses the
        //      DM outright and leaves a metadata-only refusal record
        //      in the DM ledger (the blocked text itself is never
        //      persisted); (b) the per-bot and per-pair daily caps
        //      brake bot↔bot volleys — refusal records count toward
        //      them like any other initiation; (c) a routine-origin
        //      initiation is bot-originated proactive work and is
        //      recorded through the shared admission audit, admitted
        //      or blocked, exactly like a routine event trigger.
        let cold = ctx.is_cold_initiation();
        let day_start = crate::server::state::now_epoch() / 86_400 * 86_400;
        if cold {
            let blocked_ticket = format!(
                "cold_dm:{}:{}:{}",
                ctx.from_bot_id, to_bot_id, day_start
            );
            // The contract's text rides this same DM, so it joins
            // the shield scan: a secret smuggled in a goal, an
            // input, or a check command blocks the DM exactly like
            // one in the task text.
            let send_text = match &contract_draft {
                Some(draft) => format!(
                    "{task}\n{context_capped}\n{}",
                    draft.shield_scan_text()
                ),
                None => format!("{task}\n{context_capped}"),
            };
            if let Err(block) = crate::server::channel_runner::shield_dm_send_classified(
                &send_text,
                &ctx.from_bot_id,
                &format!("botmsg_dm_{to_bot_id}"),
            ) {
                // Refusal record: who tried, to whom, when, and the
                // shield's class label — never the blocked text. A
                // storage failure is logged server-side but must
                // never soften the refusal itself: the DM stays
                // unsent either way.
                let origin_label = match ctx.origin {
                    DmOrigin::Routine => "routine",
                    DmOrigin::Direct => "direct",
                    DmOrigin::Group => "group",
                };
                if let Err(e) = self.state.storage.create_blocked_bot_dm(
                    &ctx.from_bot_id,
                    &ctx.from_bot_name,
                    &to_bot_id,
                    &to_bot_name_real,
                    ctx.depth + 1,
                    block.store_class.label(),
                    origin_label,
                ) {
                    eprintln!("[boom-core] DM refusal record failed: {e:?}");
                }
                if ctx.origin == DmOrigin::Routine {
                    record_cold_dm_admission(ctx, false, &block.reason, blocked_ticket);
                }
                return Err(block.reason);
            }
            let sent_today = self.state.storage.count_cold_dm_initiations(
                &ctx.from_bot_id,
                None,
                day_start,
            );
            let pair_today = self.state.storage.count_cold_dm_initiations(
                &ctx.from_bot_id,
                Some(&to_bot_id),
                day_start,
            );
            if let Err(reason) = check_cold_dm_caps(sent_today, pair_today) {
                if ctx.origin == DmOrigin::Routine {
                    record_cold_dm_admission(ctx, false, &reason, blocked_ticket);
                }
                return Err(reason);
            }
        }

        // 3. Multi-group scoping: does the recipient share the initiating group?
        //    - Yes → group DM: log the handoff to that transcript.
        //    - No  → global DM: group_id = None, inbox only.
        let dm_group_id: Option<String> = match &ctx.group_id {
            Some(gid) => {
                let group = self.state.storage.get_bot_group(gid);
                match group {
                    Some(g) if g.bot_ids.iter().any(|id| id == &to_bot_id) => Some(gid.clone()),
                    _ => None,
                }
            }
            None => None,
        };
        // 4. Persist the DM as pending BEFORE running the turn, so even a
        //    crash leaves a trace.
        let dm_depth = ctx.depth + 1;
        let dm = self
            .state
            .storage
            .create_bot_dm(
                dm_group_id.as_deref(),
                &ctx.from_bot_id,
                &ctx.from_bot_name,
                &to_bot_id,
                &to_bot_name_real,
                task.trim(),
                &context_capped,
                dm_depth,
                ctx.reply_to_msg_id.as_deref(),
            )
            .map_err(|e| {
                // The detail stays server-side; the sender bot gets
                // an actionable sentence, not a storage Debug dump.
                eprintln!("[boom-core] DM persist failed: {e:?}");
                "the DM could not be saved, so it was not sent. Do the task yourself \
                 or retry the DM once."
                    .to_string()
            })?;

        // Parallel-chat §2.7: attribute this DM to the group
        // dispatch that created it. The dispatch's `turn_id` rides
        // the turn-meta task-local (installed by the group route
        // around the dispatch, and re-installed by
        // `spawn_prepared_dm` for detached recipient turns), so the
        // route can attach exactly this dispatch's DMs to its
        // response — the `dm_before` snapshot diff it replaces
        // breaks the moment two dispatches run concurrently. Cold
        // DMs (no group context) are not dispatch DMs and are not
        // recorded.
        let origin_turn_id = if ctx.group_id.is_some() {
            crate::server::turn_pool::current_turn_id()
        } else {
            None
        };
        if let Some(tid) = &origin_turn_id {
            record_dispatch_dm(tid, &dm.id);
        }

        // 4.5. Routine-origin cold DM admitted: complete the
        //      admission record opened by the guards in step 2.5,
        //      keyed by the real DM id.
        if cold && ctx.origin == DmOrigin::Routine {
            record_cold_dm_admission(
                ctx,
                true,
                "routine-origin cold DM passed send shield + daily caps",
                dm.id.clone(),
            );
        }

        // 4.6. Work contract: bind the sender's draft to this DM
        //      as a durable record. Every guard has passed by now.
        //      A contract that cannot be persisted fails the DM
        //      honestly — running the assignment UNVERIFIED while
        //      the sender believes it is gated would be a lie.
        let contract: Option<WorkContract> = match &contract_draft {
            Some(draft) => match work_contract::create_contract(
                &dm.id,
                &ctx.from_bot_id,
                &ctx.from_bot_name,
                &to_bot_id,
                &to_bot_name_real,
                draft,
            ) {
                Ok(contract) => Some(contract),
                Err(e) => {
                    eprintln!("[boom-core] work contract persist failed: {e}");
                    let _ = self.state.storage.resolve_bot_dm(
                        &dm.id,
                        Some("the work contract could not be saved, so the assignment was not run"),
                        DmStatus::Failed,
                    );
                    return Err(
                        "the work contract could not be saved, so the DM was not run. \
                         Retry the DM, or send it without a contract."
                            .to_string(),
                    );
                }
            },
            None => None,
        };

        // 5. Visible handoff: the handoff shows in the conversation.
        //    Group DMs get a collapsed marker in the transcript; global DMs don't.
        //    SUNSET: the group log is read-only, so the marker write is
        //    skipped — the DM itself (the sanctioned 1:1 path) still
        //    runs and its record still lands in the DM store; only the
        //    group-transcript furniture is gone.
        if let Some(gid) = dm_group_id.as_ref().filter(|_| !groups_read_only()) {
            let task_preview: String = task.trim().chars().take(120).collect();
            // The `[dm:<id>]` prefix lets the frontend fetch the full DM
            // record (task / reply / status) when the user expands the card.
            // The marker text is KEPT as the fallback for old rows; the
            // structured discriminator is `dm_id` in the meta
            // (persist-design §3.4 #7 / §5).
            let meta = GroupMessageMeta {
                dm_id: Some(dm.id.clone()),
                ..GroupMessageMeta::default()
            };
            let _ = self.state.storage.add_bot_group_message(
                gid,
                DM_TRANSCRIPT_MARKER,
                &format!("🤖 {} → {}", ctx.from_bot_name, to_bot_name_real),
                &format!("[dm:{}] 💬 Private DM (depth {dm_depth}): {task_preview}", dm.id),
                &meta,
            );
        }

        // 6. Build the recipient's turn.
        //    Group DM → group roster + group session; global → all-bots roster.
        let roster_text = if let Some(gid) = &dm_group_id {
            let g = self.state.storage.get_bot_group(gid);
            match g {
                Some(group) => {
                    let chief = crate::storage::BotGroupStore::effective_chief(&group)
                        .unwrap_or_default();
                    group
                        .bot_ids
                        .iter()
                        .filter_map(|id| self.state.storage.get_bot(id))
                        .map(|b| roster_line(&b.id, &b.name, &b.description, b.id == chief))
                        .collect::<Vec<_>>()
                        .join("\n")
                }
                None => String::new(),
            }
        } else {
            all_bots
                .iter()
                .map(|b| roster_line(&b.id, &b.name, &b.description, false))
                .collect::<Vec<_>>()
                .join("\n")
        };
        // The DM task is this turn's query: the recipient's own
        // learned lessons ranked against it ride in the base prompt
        // (closed learning loop — same seam as 1:1 turns).
        let dm_ctx = resolve_bot_context(&self.state, Some(&to_bot_id), Some(task))
            .map_err(|e| format!("cannot start the DM: {}", e.message()))?;
        let base_prompt = dm_ctx.system_prompt;
        let dm_system = format!(
            "{}\n\n---\nTEAM ROSTER (for dm_bot, if you must delegate further):\n{}\n\n{}",
            base_prompt.as_deref().unwrap_or(""),
            roster_text,
            crate::groups::dm::dm_tool_instructions(),
        );
        // Mandate by strength: an assignment whose chain traces to
        // an inferred origin (routine / initiative / bot chain, not
        // a direct owner instruction) narrows the recipient's scope
        // — the block rides the SYSTEM prompt (the primary-block
        // append pattern), embedding the assignment and the original
        // request verbatim with its stop-and-report list. Direct
        // owner-instructed assignments carry no block.
        let dm_system = match dm_mandate_block(ctx.strength, task.trim(), ctx.origin_request.as_deref()) {
            Some(block) => format!("{dm_system}\n\n---\n{block}"),
            None => dm_system,
        };
        // Multilingual: reply in the task's language.
        let lang = crate::server::language::resolve_language(task, None);
        let lang_rule = crate::server::language::language_directive(lang.as_deref());
        // A group DM is attributed to its group in the recipient's
        // prompt: the recipient may sit in several groups, and the
        // prompt itself must say which group's work this is.
        let dm_group_name = dm_group_id.as_ref().and_then(|gid| {
            self.state
                .storage
                .get_bot_group(gid)
                .map(|g| g.name)
        });
        let mut prompt = format!(
            "{}\n\n{}",
            dm_recipient_prompt(
                &ctx.from_bot_name,
                task.trim(),
                &context_capped,
                dm_depth,
                dm_group_name.as_deref(),
                ctx.origin_request.as_deref(),
            ),
            lang_rule,
        );
        // Contracted assignment: the fixed procedure frame rides
        // the recipient prompt — the same canonical block for
        // every model, so the procedure cannot drift with the
        // recipient's phrasing habits.
        if let Some(contract) = &contract {
            prompt = format!(
                "{prompt}\n\n{}",
                work_contract::contract_prompt_block(contract)
            );
        }

        // 7. Build the nested context for the recipient's turn.
        //    Session: per-group for group DMs, per-bot DM session for global.
        let session_id = match &dm_group_id {
            Some(gid) => format!("botmsg_{gid}_{to_bot_id}"),
            None => format!("botmsg_dm_{to_bot_id}"),
        };
        let mut chain = ctx.chain.clone();
        chain.push(to_bot_id.clone());
        let nested_ctx = DmContext {
            group_id: dm_group_id.clone(),
            from_bot_id: to_bot_id.clone(),
            from_bot_name: to_bot_name_real.clone(),
            depth: dm_depth,
            chain,
            reply_to_msg_id: ctx.reply_to_msg_id.clone(),
            origin: ctx.origin,
            // The chain inherits the root's original request and
            // strength unchanged: a deeper recipient verifies
            // against the same source, under the same mandate.
            origin_request: ctx.origin_request.clone(),
            strength: ctx.strength,
            executor: ctx.executor.clone(),
        };
        // The ack text is COMPUTED here but POSTED only when the
        // recipient's turn actually starts (`record_dm_ack` at the
        // top of `run_prepared_dm`): prepare is queueing, not
        // take-up. Non-work assignments get no ack at all.
        let ack_text = if is_acknowledgeable_assignment(task) {
            Some(dm_ack_text(&ctx.from_bot_name, task.trim()))
        } else {
            None
        };
        Ok(PreparedDm {
            dm_id: dm.id.clone(),
            from_bot_name: ctx.from_bot_name.clone(),
            to_bot,
            to_bot_name: to_bot_name_real,
            prompt,
            dm_system,
            ack_text,
            tool_index_at: dm_ctx.tool_index_at,
            session_id,
            nested_ctx,
            dm_group_id,
            contract,
            origin_turn_id,
        })
    }

    /// Run a prepared DM's recipient turn and persist the outcome.
    async fn run_prepared_dm(&self, prepared: PreparedDm) -> Result<String, String> {
        // Take-up: the recipient's turn is actually starting NOW
        // (this runs inside the detached worker, sync and async
        // alike), so the assignment ack fires here — exactly once,
        // durably claimed on the DM row (see `record_dm_ack`).
        record_dm_ack(&self.state, &prepared);
        // Contracted assignment: the exchange runs the contract
        // loop (turn → machine verification → repair/escalation)
        // instead of the plain reply path.
        if let Some(contract) = prepared.contract.clone() {
            return self.run_contracted_dm(prepared, contract).await;
        }
        let to_bot_name_real = prepared.to_bot_name.clone();
        let turn_result = DM_CONTEXT
            .scope(
                prepared.nested_ctx.clone(),
                run_dm_bot_turn(
                    &self.state,
                    &prepared.session_id,
                    &prepared.to_bot,
                    prepared.prompt.clone(),
                    Some(prepared.dm_system.clone()),
                    prepared.tool_index_at,
                ),
            )
            .await;
        match turn_result {
            Ok(reply) => {
                // This is the single chokepoint for bot-to-bot DM
                // replies: both `send_dm` (sync — the reply is also
                // returned to the sender bot, which may quote it into
                // the group) and `send_dm_async` (the reply lands in
                // the DM thread) run through here. Strip handoff
                // directives AND raw tool/JSON dumps before the reply
                // is persisted via `resolve_bot_dm` or handed back.
                let visible = sanitize_group_text(&strip_handoff_lines(&reply));
                // Secret-egress: DM replies were the one bot-reply
                // surface with NO shield scan (group replies shield
                // at `persist_reply`, channel replies in the runner).
                // A known-secret hit must be withheld HERE — before
                // `resolve_bot_dm` persists it, before the sync
                // return hands it to the sender bot (which may quote
                // it into the group), and before the coordination
                // segment renders it into the group transcript — with
                // the exact channel/group semantics: fixed notice
                // substituted, interception audited label-only.
                let visible = crate::server::channel_runner::shield_dm_reply(
                    &visible,
                    &prepared.to_bot.id,
                    &prepared.session_id,
                );
                let _ = self.state.storage.resolve_bot_dm(
                    &prepared.dm_id,
                    Some(&visible),
                    DmStatus::Replied,
                );
                // BITE 4: the group record gains the result on the
                // exchange's existing __dm__ marker — the asker, the
                // asked, and what came back are visible IN the group.
                record_dm_coordination(
                    &self.state,
                    prepared.dm_group_id.as_deref(),
                    &prepared.dm_id,
                    &prepared.from_bot_name,
                    &prepared.to_bot_name,
                    &DmStatus::Replied,
                    Some(&visible),
                );
                Ok(visible)
            }
            Err(e) => {
                // The sender bot (and the DM record the owner reads)
                // gets the error's human message — never the Debug
                // dump of the API error struct (status codes, field
                // names: mechanism jargon on a bot-to-bot surface).
                let reason = e.message().to_string();
                let _ = self.state.storage.resolve_bot_dm(
                    &prepared.dm_id,
                    Some(&reason),
                    DmStatus::Failed,
                );
                // BITE 4: a failed exchange still completes the
                // marker — with an explicit no-result segment, not
                // silence (see dm_coordination_segment).
                record_dm_coordination(
                    &self.state,
                    prepared.dm_group_id.as_deref(),
                    &prepared.dm_id,
                    &prepared.from_bot_name,
                    &prepared.to_bot_name,
                    &DmStatus::Failed,
                    None,
                );
                Err(format!(
                    "@{to_bot_name_real} failed to reply: {reason}. \
                     Continue without their help or try a different approach."
                ))
            }
        }
    }

    /// The contracted exchange: recipient turn → machine
    /// verification → repair turn with the exact gaps → …
    /// escalation. Runs instead of the plain reply path when the
    /// DM carries a work contract.
    ///
    /// Every turn is leashed like any DM turn
    /// ([`DM_RECIPIENT_LEASH_SECS`]); a turn that fails or times
    /// out still goes through the gate — its partial work is
    /// measured like any other attempt, so a bot cannot dodge
    /// verification by erroring. The DM resolves Replied ONLY with
    /// the core-rendered verified result; an escalation resolves
    /// it Failed with the true status + gap list (the owner's DM
    /// inbox is the escalation surface, and the sender is told
    /// plainly the work does not count as done).
    async fn run_contracted_dm(
        &self,
        prepared: PreparedDm,
        contract: WorkContract,
    ) -> Result<String, String> {
        let to_bot_name_real = prepared.to_bot_name.clone();
        let slot = Arc::new(std::sync::Mutex::new(None));
        let ident = work_contract::VerifyIdentity {
            bot_id: prepared.to_bot.id.clone(),
            session_id: prepared.session_id.clone(),
        };
        let mut round: u8 = 0;
        let mut prompt = prepared.prompt.clone();
        loop {
            let active = ActiveWork {
                contract_id: contract.id.clone(),
                slot: slot.clone(),
            };
            let turn = DM_CONTEXT.scope(
                prepared.nested_ctx.clone(),
                ACTIVE_WORK.scope(
                    active,
                    run_dm_bot_turn(
                        &self.state,
                        &prepared.session_id,
                        &prepared.to_bot,
                        prompt.clone(),
                        Some(prepared.dm_system.clone()),
                        prepared.tool_index_at,
                    ),
                ),
            );
            let turn_outcome = tokio::time::timeout(
                std::time::Duration::from_secs(DM_RECIPIENT_LEASH_SECS),
                turn,
            )
            .await;
            // This turn's submission (the next turn overwrites the
            // slot; a turn with no work_submit call submits None).
            let submission = slot
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take();
            let turn_gap = match &turn_outcome {
                Ok(Ok(_)) => None,
                Ok(Err(e)) => Some(format!(
                    "the recipient's turn did not complete ({})",
                    e.message()
                )),
                Err(_) => Some("the recipient's turn timed out".to_string()),
            };
            let mut attempt = work_contract::verify_attempt(
                &contract,
                submission.as_ref(),
                round,
                &ident,
            )
            .await;
            if let Some(gap) = turn_gap {
                attempt.gaps.insert(0, gap);
            }
            let verdict = work_contract::decide(&attempt, submission.as_ref());
            work_contract::record_attempt(&contract.id, attempt.clone());
            match verdict {
                Verdict::Verified => {
                    let (result, evidence) = submission
                        .map(|s| (s.result, s.evidence))
                        .unwrap_or_default();
                    work_contract::close_verified(&contract.id, result, evidence);
                    let fresh =
                        work_contract::get_contract(&contract.id).unwrap_or(contract.clone());
                    let rendered = work_contract::render_verified_result(&fresh, &attempt);
                    // Same egress shield as every DM reply: the
                    // rendered result carries recipient-authored
                    // field values, and a known secret in one is
                    // withheld before it can reach the sender.
                    let visible = crate::server::channel_runner::shield_dm_reply(
                        &rendered,
                        &prepared.to_bot.id,
                        &prepared.session_id,
                    );
                    let _ = self.state.storage.resolve_bot_dm(
                        &prepared.dm_id,
                        Some(&visible),
                        DmStatus::Replied,
                    );
                    record_dm_coordination(
                        &self.state,
                        prepared.dm_group_id.as_deref(),
                        &prepared.dm_id,
                        &prepared.from_bot_name,
                        &prepared.to_bot_name,
                        &DmStatus::Replied,
                        Some(&visible),
                    );
                    return Ok(visible);
                }
                Verdict::Repair(_) => {
                    round += 1;
                    prompt = work_contract::repair_prompt_block(&contract, &attempt);
                }
                Verdict::Escalate(reason) => {
                    work_contract::close_escalated(&contract.id, &reason);
                    let text = work_contract::render_escalation(&contract, &attempt, &reason);
                    let visible = crate::server::channel_runner::shield_dm_reply(
                        &text,
                        &prepared.to_bot.id,
                        &prepared.session_id,
                    );
                    let _ = self.state.storage.resolve_bot_dm(
                        &prepared.dm_id,
                        Some(&visible),
                        DmStatus::Failed,
                    );
                    record_dm_coordination(
                        &self.state,
                        prepared.dm_group_id.as_deref(),
                        &prepared.dm_id,
                        &prepared.from_bot_name,
                        &prepared.to_bot_name,
                        &DmStatus::Failed,
                        None,
                    );
                    self.state.api_log(format!(
                        "work contract {} escalated to owner: {reason}",
                        contract.id
                    ));
                    return Err(format!(
                        "@{to_bot_name_real}'s contracted work was NOT verified complete — \
                         the contract stays open and the owner has the true status and the \
                         gap list. Do not present this work as done. Reason: {reason}"
                    ));
                }
            }
        }
    }

    /// Spawn a prepared DM's recipient turn as a DETACHED task and
    /// hand back a receiver for its outcome.
    ///
    /// The task owns the DM row's resolution end to end: inside,
    /// `run_prepared_dm` resolves Replied/Failed; if the turn exceeds
    /// `leash`, the task resolves Timeout itself (BITE 4: that branch
    /// is a completion path of its own, so it also records the
    /// coordination segment). Detaching is load-bearing for the SYNC
    /// path: `tools/dm.rs` enforces DM_TIMEOUT_SECS by DROPPING the
    /// send future, which used to abort the recipient's turn
    /// mid-flight and strand the persisted row at `pending` forever —
    /// observed live with group DMs whose recipient had already done
    /// the work (the row never reached a terminal status and no sweep
    /// reconciles it). A spawned task is never dropped by the
    /// caller's timeout, so every persisted DM resolves.
    fn spawn_prepared_dm(
        &self,
        prepared: PreparedDm,
        leash: std::time::Duration,
    ) -> tokio::sync::oneshot::Receiver<Result<String, String>> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let state = self.state.clone();
        let worker = GroupDmExecutor { state: state.clone() };
        let dm_id = prepared.dm_id.clone();
        // BITE 4: the timeout branch below is a completion path of
        // its own (the dropped turn never reaches run_prepared_dm's
        // resolve), so it needs the coordination coordinates too.
        let coord_group_id = prepared.dm_group_id.clone();
        let coord_from = prepared.from_bot_name.clone();
        let coord_to = prepared.to_bot_name.clone();
        // A contracted exchange killed by the outer leash must not
        // leave its contract record silently open: close it as
        // escalated with the true reason.
        let coord_contract_id = prepared.contract.as_ref().map(|c| c.id.clone());
        tokio::spawn(async move {
            // A spawned task does not inherit task-locals: re-scope
            // the bot-factory context for the recipient's turn — the
            // recipient must run under its OWN scope, not the sender's
            // (identity-sensitive tools resolve per-bot, A2-W3-01).
            let group_id = prepared.dm_group_id.clone();
            let bot_id = prepared.to_bot.id.clone();
            let bot_name = prepared.to_bot_name.clone();
            // Parallel-chat §2.7: a spawned task inherits no
            // task-locals, so the origin dispatch's `turn_id` is
            // re-installed as this worker's turn-meta — DMs the
            // recipient creates during its turn then attribute to
            // the dispatch that started the chain (see
            // `prepare_dm`), not to a sibling dispatch. Only the
            // turn_id is load-bearing here; seq/key are the
            // dispatch's own and are not re-derivable in the worker.
            let origin_turn_id = prepared.origin_turn_id.clone();
            let run = async move {
                match origin_turn_id {
                    Some(tid) => {
                        crate::server::turn_pool::scope_turn_meta(
                            crate::server::turn_pool::TurnMeta {
                                turn_id: tid,
                                seq: 0,
                                key: String::new(),
                            },
                            worker.run_prepared_dm(prepared),
                        )
                        .await
                    }
                    None => worker.run_prepared_dm(prepared).await,
                }
            };
            let run = super::bots::with_primary_note_scope(&state, &bot_id, run);
            let outcome = tokio::time::timeout(
                leash,
                super::bots::with_bot_factory_scope(&state, group_id, &bot_id, &bot_name, run),
            )
            .await;
            let outcome = match outcome {
                Ok(result) => result,
                Err(_) => {
                    if let Some(contract_id) = &coord_contract_id {
                        work_contract::close_escalated(
                            contract_id,
                            "the DM exchange timed out before verification completed",
                        );
                    }
                    let _ = state.storage.resolve_bot_dm(
                        &dm_id,
                        Some("No reply — the bot did not answer in time."),
                        DmStatus::Timeout,
                    );
                    record_dm_coordination(
                        &state,
                        coord_group_id.as_deref(),
                        &dm_id,
                        &coord_from,
                        &coord_to,
                        &DmStatus::Timeout,
                        None,
                    );
                    Err(format!(
                        "@{coord_to} did not reply in time — this DM is closed as timed out \
                         and no result will arrive for it. Do not invent their answer: \
                         cover that part yourself as your own work, or tell the user \
                         plainly that it could not be completed."
                    ))
                }
            };
            // A dropped receiver (the async path, or a sync caller
            // whose own timeout already fired) is fine — the resolve
            // above is the point; the reply itself is a bonus.
            let _ = tx.send(outcome);
        });
        rx
    }
}

#[async_trait::async_trait]
impl DmExecutor for GroupDmExecutor {
    async fn send_dm(
        &self,
        ctx: &DmContext,
        to_bot_name: &str,
        task: &str,
        context: &str,
    ) -> Result<String, String> {
        let prepared = self.prepare_dm(ctx, to_bot_name, task, context).await?;
        // The recipient's turn runs DETACHED (see spawn_prepared_dm):
        // the sync caller in tools/dm.rs drops its wait at
        // DM_TIMEOUT_SECS, and an inline future dropped mid-turn would
        // orphan the persisted row at `pending` forever. Awaiting the
        // outcome channel preserves the sync contract — the reply
        // still returns to the sender — while the row's resolution no
        // longer depends on the caller still waiting.
        //
        // The wait is registered for its whole duration: the wiring
        // park oracle freezes the sender turn's watchdog while a bot
        // is blocked on a DM reply (a bounded teammate wait, like a
        // broker park), so waiting out the recipient's full leash
        // never reads as a stall. The guard unregisters on drop —
        // reply, error, caller timeout or turn cancel alike.
        let _dm_wait = register_dm_wait(&ctx.from_bot_id);
        let leash = exchange_leash(&prepared);
        let rx = self.spawn_prepared_dm(prepared, leash);
        rx.await.unwrap_or_else(|_| {
            Err(format!(
                "@{to_bot_name} did not reply — the DM ended unexpectedly before an \
                 answer came back. Treat it as no result."
            ))
        })
    }

    async fn send_dm_async(
        &self,
        ctx: &DmContext,
        to_bot_name: &str,
        task: &str,
        context: &str,
    ) -> Result<String, String> {
        // Same guards + persistence as the sync path; only the reply
        // timing differs: the receiving Bot wakes, handles the
        // request, and can reply later — visible in the DM thread.
        let prepared = self.prepare_dm(ctx, to_bot_name, task, context).await?;
        let dm_id = prepared.dm_id.clone();
        let leash = exchange_leash(&prepared);
        let _rx = self.spawn_prepared_dm(prepared, leash);
        Ok(dm_id)
    }
}

/// Total leash for one DM exchange: the plain recipient leash,
/// or — for a contracted DM — the contract budget (every repair
/// round is a full turn, plus the verification allowance), so the
/// detached worker is never killed mid-verification by a leash
/// sized for a single turn.
fn exchange_leash(prepared: &PreparedDm) -> std::time::Duration {
    if prepared.contract.is_some() {
        std::time::Duration::from_secs(work_contract::CONTRACT_EXCHANGE_LEASH_SECS)
    } else {
        std::time::Duration::from_secs(DM_RECIPIENT_LEASH_SECS)
    }
}

/// Build the `DmContext` + executor for a group turn, then run `f` inside
/// its scope. Every group turn (chief triage, specialist, mention, fan-out)
/// goes through here so `dm_bot` is always available with correct guards.
async fn with_dm_scope<F, T>(
    state: &AppState,
    group: &BotGroup,
    from_bot_id: &str,
    from_bot_name: &str,
    reply_to_msg_id: Option<String>,
    f: F,
) -> T
where
    F: std::future::Future<Output = T>,
{
    // Plain form: no root request text carried, owner-instructed
    // strength (the historical group-turn default).
    with_dm_scope_origin(
        state,
        group,
        from_bot_id,
        from_bot_name,
        reply_to_msg_id,
        None,
        DmStrength::OwnerInstructed,
        f,
    )
    .await
}

/// [`with_dm_scope`] carrying the dispatch's root facts: the
/// original request text (`origin_request` — the message that
/// opened this dispatch, verbatim) and the chain's authorisation
/// `strength` (owner-instructed for owner dispatches, inferred for
/// bot-originated fan-out). A `dm_bot` call inside inherits both,
/// so the DM recipient can verify against the source and works
/// under the right mandate.
#[allow(clippy::too_many_arguments)]
async fn with_dm_scope_origin<F, T>(
    state: &AppState,
    group: &BotGroup,
    from_bot_id: &str,
    from_bot_name: &str,
    reply_to_msg_id: Option<String>,
    origin_request: Option<String>,
    strength: DmStrength,
    f: F,
) -> T
where
    F: std::future::Future<Output = T>,
{
    let executor = Arc::new(GroupDmExecutor {
        state: state.clone(),
    });
    // The chain starts with the sender: ping-pong detection needs it.
    let ctx = DmContext {
        group_id: Some(group.id.clone()),
        from_bot_id: from_bot_id.to_string(),
        from_bot_name: from_bot_name.to_string(),
        depth: 0,
        chain: vec![from_bot_id.to_string()],
        reply_to_msg_id,
        origin: DmOrigin::Group,
        origin_request,
        strength,
        executor,
    };
    let group_id = group.id.clone();
    DM_CONTEXT
        .scope(
            ctx,
            super::bots::with_bot_factory_scope(
                state,
                Some(group_id),
                from_bot_id,
                from_bot_name,
                super::bots::with_primary_note_scope(state, from_bot_id, f),
            ),
        )
        .await
}

/// Build the `DmContext` for a COLD DM scope: a non-group bot turn
/// (1:1 chat, channel, routine). `group_id` is `None` and depth 0, so
/// a `dm_bot` call from inside is a cold initiation and the executor
/// applies the cold guards (send shield, daily caps, routine
/// admission audit). The chain starts with the sender, exactly like
/// a group scope.
/// Boot reconciliation for bot-to-bot DMs (Primary Bot design
/// §3.5/Q24, mirroring `goal_runner::reconcile_at`): DM rows still
/// `pending` past the recipient leash are resolved to `timeout`.
/// The detached task that would have resolved them died with the
/// previous process; without this sweep the row stays `pending`
/// forever and the sender's results block (terminal outcomes only)
/// never shows it — a dead delegation would be silently invisible.
/// Called from the real serve paths only, like every other boot
/// reconciliation.
pub(crate) fn reconcile_stale_dms_at_boot(state: &AppState) {
    let resolved = state.storage.reconcile_stale_pending_dms(
        crate::server::state::now_epoch(),
        DM_RECIPIENT_LEASH_SECS as i64,
    );
    if resolved > 0 {
        eprintln!(
            "[boom-core] boot reconcile: resolved {resolved} stale pending bot DM(s) to timeout"
        );
    }
}

/// Cold-DM context carrying the root turn's original request
/// text (the owner's / channel sender's message, verbatim), so a
/// cold DM opened from this turn hands the recipient the source to
/// verify against. Strength derives from the origin (routine →
/// inferred, direct → owner-instructed).
pub(crate) fn cold_dm_context_with_origin(
    state: &AppState,
    from_bot_id: &str,
    from_bot_name: &str,
    origin: DmOrigin,
    origin_request: Option<String>,
) -> DmContext {
    DmContext {
        group_id: None,
        from_bot_id: from_bot_id.to_string(),
        from_bot_name: from_bot_name.to_string(),
        depth: 0,
        chain: vec![from_bot_id.to_string()],
        reply_to_msg_id: None,
        origin,
        origin_request,
        strength: origin.root_strength(),
        executor: Arc::new(GroupDmExecutor {
            state: state.clone(),
        }),
    }
}

/// Run `f` inside a cold DM scope for bot `from_bot_id`, UNLESS a
/// `DM_CONTEXT` is already set — an enclosing group/DM scope always
/// wins (its chain and depth are the real guards for that turn).
/// This is the entry every non-group bot turn wraps itself in so
/// `dm_bot` works from 1:1 chats, channels and routines alike.
pub(crate) async fn with_cold_dm_scope<F, T>(
    state: &AppState,
    from_bot_id: &str,
    from_bot_name: &str,
    origin: DmOrigin,
    f: F,
) -> T
where
    F: std::future::Future<Output = T>,
{
    with_cold_dm_scope_origin(state, from_bot_id, from_bot_name, origin, None, f).await
}

/// [`with_cold_dm_scope`] carrying the root turn's original request
/// text (see [`cold_dm_context_with_origin`]).
pub(crate) async fn with_cold_dm_scope_origin<F, T>(
    state: &AppState,
    from_bot_id: &str,
    from_bot_name: &str,
    origin: DmOrigin,
    origin_request: Option<String>,
    f: F,
) -> T
where
    F: std::future::Future<Output = T>,
{
    if DM_CONTEXT.try_with(|_| ()).is_ok() {
        return f.await;
    }
    let ctx = cold_dm_context_with_origin(state, from_bot_id, from_bot_name, origin, origin_request);
    DM_CONTEXT.scope(ctx, f).await
}

/// Record one routine-origin cold-DM initiation in the shared
/// admission audit (`admission-decisions.jsonl`, the same log the
/// management surface reads for routine event triggers). A cold DM
/// from a routine is bot-originated proactive work — the admission
/// system's hard rule is that bot-originated work is never silent —
/// so admitted AND guard-blocked attempts are both recorded.
/// `ticket_id` is the DM row id when admitted, a deterministic
/// would-be key when blocked before persistence.
fn record_cold_dm_admission(ctx: &DmContext, admitted: bool, reason: &str, ticket_id: String) {
    use crate::server::admission::{AdmissionRecord, SenderKind};
    let record = AdmissionRecord {
        ts: crate::server::state::now_epoch(),
        source: "cold_dm".to_string(),
        bot_id: ctx.from_bot_id.clone(),
        channel: "dm".to_string(),
        chat_id: None,
        sender: Some(ctx.from_bot_name.clone()),
        sender_kind: SenderKind::Bot.as_str().to_string(),
        decision: if admitted { "admitted" } else { "ignored" }.to_string(),
        reason: reason.to_string(),
        job_id: None,
        ticket_id,
    };
    crate::server::admission::record_decision(&record);
}

/// The root facts a group dispatch hands to its turns' DM scopes:
/// the original request text that opened the dispatch (verbatim)
/// and the chain's authorisation strength. Owner dispatches are
/// owner-instructed; a bot-originated fan-out dispatch is inferred
/// (its root is a bot's message, not the owner's instruction).
#[derive(Clone)]
struct DmRoot {
    origin_request: Option<String>,
    strength: DmStrength,
}

impl DmRoot {
    fn owner(text: &str) -> Self {
        DmRoot {
            origin_request: Some(text.to_string()),
            strength: DmStrength::OwnerInstructed,
        }
    }
    fn inferred(text: &str) -> Self {
        DmRoot {
            origin_request: Some(text.to_string()),
            strength: DmStrength::Inferred,
        }
    }
}

/// Invoke a handoff target: run the specialist's turn on `task`, persist
/// the stripped reply, and return `(reply_json, nested_handoffs)`.
/// Nested handoffs are parsed and returned, not executed here — the
/// chief flow runs them as one extra wave (and drops that wave's own
/// nested directives), so delegation chains are two waves deep at most
/// and cannot loop.
async fn invoke_handoff(
    state: &AppState,
    group: &BotGroup,
    chief_id: &str,
    target_bot_id: &str,
    task: &str,
    sender_name: &str,
    exclude_msg_id: Option<&str>,
    progress: GroupProgress,
    images: &[crate::harness::types::MessageImage],
    mode: Option<&str>,
    framing: TurnFraming,
    dm_root: DmRoot,
) -> Result<(Value, Vec<crate::groups::Handoff>), ApiError> {
    let bot = state
        .storage
        .get_bot(target_bot_id)
        .ok_or_else(|| ApiError::not_found(format!("unknown bot_id: '{target_bot_id}'")))?;
    let roster = build_roster(state, group, chief_id);
    // The delegated task is this turn's query: the target's own
    // learned lessons ranked against it ride in the base prompt.
    let handoff_ctx = resolve_bot_context(state, Some(&bot.id), Some(task))?;
    let base_prompt = handoff_ctx.system_prompt;
    // A handoff turn is delegated work by construction: it carries
    // the work framing (it never carried the social
    // PERSONALITY_RULE, so nothing social is removed here) — EXCEPT
    // the light shapes, where the work framing's plan-and-deliver
    // machinery is exactly the escalation the parity program
    // measured (battery (f)'s follow-up; held-out H1's first turn):
    // the matching light framing replaces it (revise the prior
    // artifact / do the small ask directly — no plan, no survey).
    let framing = framing.rule();
    let system_prompt = Some(format!(
        "{}\n\n{}",
        specialist_group_prompt(
            &bot.name,
            &group.name,
            &roster,
            base_prompt.as_deref().unwrap_or(""),
        ),
        framing
    ));
    let context = group_context_prefix(state, &group.id, &bot.id, exclude_msg_id);
    let prompt = format!(
        "{context}{sender_name} (via chief delegation) asks you to do this task:\n\n{task}\n\nDo it now, then report back to the group as a chat message in your own words — never paste raw tool output. If the task truly belongs to a teammate's expertise, you may hand it off with [HANDOFF:@name] at the end."
    );
    let (raw, trace) = with_dm_scope_origin(state, group, &bot.id, &bot.name, None, dm_root.origin_request, dm_root.strength, async {
        run_group_bot_turn(state, &group.id, &bot, prompt, system_prompt, handoff_ctx.tool_index_at, progress, images, mode).await
    })
    .await?;
    let nested = parse_handoffs(&raw);
    let visible = strip_handoff_lines(&raw);
    let reply_json = persist_reply(state, &group.id, &bot, &visible, trace.finish())?;
    Ok((reply_json, nested))
}

/// `POST /api/bot-groups/{id}/message` — body `{text, from_bot_id?}`.
///
/// **Mention flow** (user message containing `@botname`): each tagged bot
/// replies directly to the user, in mention order — no chief triage.
///
/// **Chief-of-Staff flow** (user message, no `from_bot_id`, no mentions):
/// 1. The chief triages the request with the full team roster.
/// 2. The chief either answers directly or delegates via
///    `[HANDOFF:@name] task` directives.
/// 3. Each delegated specialist runs a real harness turn; its reply is
///    persisted and returned.
/// 4. When specialists were involved, the chief synthesizes one final
///    answer from their results.
///
/// **Fan-out flow** (a bot sent the message): every other member replies
/// in group order (legacy behavior), each with the team roster in context
/// so they can hand off via `[HANDOFF:@name]` (one level deep).
///
/// Body `{text, from_bot_id?}` → 200 `{ok: true, replies: [...],
/// chief_reply?}`. Blank `text` → 400, unknown group/sender → 404, no LLM
/// provider → 503, turn queue full → 429, failed turn → 500. Replies are never
/// faked.
pub async fn post_group_message(
    State(state): State<AppState>,
    Path(group_id): Path<String>,
    headers: HeaderMap,
    JsonBody(body): JsonBody,
) -> Result<Response, ApiError> {
    // SUNSET: no posts into a group any more — neither the owner's
    // messages nor a bot's `from_bot_id` dispatch. The refusal comes
    // before attachment validation so a refused post has no side
    // effects at all (nothing stored, nothing persisted).
    if groups_read_only() {
        return Err(group_read_only_error());
    }
    // Attachments ride the same validation as the 1:1 chat route; a
    // message may carry images and/or videos with no text at all.
    // Videos are not vision input: validation has already stored
    // them under `$BOOM_HOME/uploads/`, and their reference lines
    // are appended to the text below so the bots can analyse them
    // with `video_analyze`.
    let turn_attachments = match body.get("images") {
        None | Some(Value::Null) => crate::server::attachments::TurnAttachments::default(),
        Some(raw) => crate::server::attachments::validate_attachments(raw)
            .map_err(ApiError::bad_request)?,
    };
    let images = turn_attachments.images;
    let text = match body.get("text").and_then(|v| v.as_str()) {
        Some(t) if !t.trim().is_empty() => t.trim().to_string(),
        _ if !images.is_empty() => "[đính kèm hình ảnh]".to_string(),
        _ if !turn_attachments.video_paths.is_empty() => "[đính kèm video]".to_string(),
        _ => return Err(ApiError::bad_request("text is required")),
    };
    let text = crate::server::attachments::append_video_references(
        &text,
        &turn_attachments.video_paths,
    );
    let had_images = !images.is_empty();
    // A message with no images of its own still shows the bots the
    // group's most recent image batch, so follow-up questions about an
    // earlier photo keep working (mirrors the 1:1 chat route).
    let images = if had_images {
        images
    } else {
        crate::server::attachments::load_session_images(&format!("grouplast_{group_id}"))
    };
    let group = state
        .storage
        .get_bot_group(&group_id)
        .ok_or_else(|| ApiError::not_found(format!("bot group not found: '{group_id}'")))?;
    let from_bot_id: Option<String> = match body.get("from_bot_id") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => return Err(ApiError::bad_request("from_bot_id must be a string")),
    };
    // No composer mode any more: every turn routes automatically
    // in the harness. A client-sent "mode" is ignored (None).
    let mode: Option<String> = None;
    // Threading: the message this one replies to, when the composer
    // was in reply mode. Stored on the message (reply_to_id) and used
    // to give the bots the parent context for this dispatch.
    let reply_to_id: Option<String> = match body.get("reply_to_id") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.clone()),
        Some(_) => return Err(ApiError::bad_request("reply_to_id must be a string")),
    };
    // Validate the sender up front; an unknown bot id is a 404 even when
    // it is not a group member (the sender may be an external bot).
    let (sender_id, sender_name) = match &from_bot_id {
        Some(id) => {
            let bot = state
                .storage
                .get_bot(id)
                .ok_or_else(|| ApiError::not_found(format!("unknown bot_id: '{id}'")))?;
            (id.clone(), bot.name.clone())
        }
        None => (String::new(), "user".to_string()),
    };

    if !state.harness.is_configured() {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            NOT_CONFIGURED_MESSAGE,
        ));
    }
    // TurnPool intake (parallel-chat P2, design §2.1/§2.7): every
    // owner message becomes an INDEPENDENT dispatch. At most 2
    // dispatches run concurrently per group (a dispatch is itself
    // several model turns — chief + specialists + synthesis); a
    // dispatch beyond the cap QUEUES FIFO instead of being refused.
    // The dispatch also counts against its lead bot's shared
    // per-bot budget (the chief for owner messages, the sender for
    // fan-out). Intake refuses only when the group's queue would
    // exceed 10 waiting dispatches → 429 "turn queue full".
    let group_key = crate::server::state::group_turn_key(&group.id);
    let budget_bot = from_bot_id.clone().or_else(|| {
        crate::storage::BotGroupStore::effective_chief(&group)
    });
    let ticket = match state
        .pool
        .begin_with_cap(&group_key, budget_bot.as_deref(), 2)
    {
        Ok(t) => t,
        Err(crate::server::turn_pool::QueueFull) => {
            return Err(ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                "turn queue full",
            ));
        }
    };
    let turn_id = ticket.turn_id.clone();
    let turn_seq = ticket.seq;

    // Persist the incoming message AT INTAKE — before the dispatch
    // waits for its pool grant — so the group history shows every
    // accepted message in arrival order even while its dispatch is
    // still queued, and the dispatch's replies can pair back to it
    // via `reply_to_id` (below). The incoming message has no harness
    // turn of its own, so its trace meta is permanently empty
    // (persist-design §3.4 #1).
    let persisted = state
        .storage
        .add_bot_group_message(
            &group.id,
            &sender_id,
            &sender_name,
            &text,
            &GroupMessageMeta {
                reply_to_id: reply_to_id.clone(),
                ..GroupMessageMeta::default()
            },
        )
        .map_err(storage_error)?;
    // Keep this message's own images with it (group history shows them)
    // and as the group's latest batch (the re-attach source above).
    if had_images {
        crate::server::attachments::save_session_images(
            &format!("groupmsg_{}", persisted.id),
            &images,
        );
        crate::server::attachments::save_session_images(
            &format!("grouplast_{}", group.id),
            &images,
        );
    }

    // Thread context for the bots: when this message replies to an
    // earlier one, the dispatch copy (never the persisted text) leads
    // with the parent so replies land in context. '@' is stripped
    // from the snippet so a quoted mention cannot re-trigger the
    // mention flow. Bot replies in this dispatch join the thread via
    // THREAD_REPLY_TO (see dispatch_group_message).
    //
    // Parallel-chat §2.7: EVERY dispatch's replies persist with
    // `reply_to_id` = this incoming message's id (not only threaded
    // replies as before), so the transcript pairs each reply with
    // its own question even when two dispatches finish out of order.
    let mut dispatch_text = text.clone();
    let thread_incoming: Option<String> = Some(persisted.id.clone());
    if let Some(rid) = &reply_to_id {
        if let Some(parent) = state
            .storage
            .list_bot_group_messages(&group.id)
            .into_iter()
            .find(|m| &m.id == rid)
        {
            let snippet: String = parent
                .text
                .chars()
                .take(120)
                .collect::<String>()
                .replace('@', "");
            dispatch_text = format!(
                "[Replying to {}: \"{}\"]\n{}",
                parent.bot_name,
                snippet.trim(),
                text
            );
        }
    }

    // No `dm_before` snapshot here any more (parallel-chat §2.7):
    // with two dispatches running concurrently a before/after diff
    // cannot tell their DMs apart. Instead, every DM created during
    // this dispatch is recorded under the dispatch's `turn_id` at
    // creation time (see `record_dispatch_dm` in `prepare_dm`), and
    // the response attaches exactly those (`attach_new_dms`).

    let wants_sse = headers
        .get(axum::http::header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.contains("text/event-stream"))
        .unwrap_or(false);

    if wants_sse {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<Value>();
        let progress = tx.clone();
        let task_state = state.clone();
        let task_group = group.clone();
        let task_text = dispatch_text.clone();
        let task_thread = thread_incoming.clone();
        let task_from = from_bot_id.clone();
        let task_sender = sender_name.clone();
        let task_images = images.clone();
        let task_mode = mode.clone();
        let task_incoming = persisted.id.clone();
        tokio::spawn(async move {
            // The pool permit lives and dies with the TASK: the
            // dispatch waits for its grant here (FIFO, max 2 running
            // per group), so a queued dispatch simply starts late —
            // the client stream stays open meanwhile.
            let _permit = task_state.pool.grant(ticket).await;
            let meta = crate::server::turn_pool::TurnMeta {
                turn_id: turn_id.clone(),
                seq: turn_seq,
                key: group_key.clone(),
            };
            let outcome = crate::harness::cancel::scope_turn_parallel(
                &group_key,
                &turn_id,
                crate::server::turn_pool::scope_turn_meta(
                    meta,
                    dispatch_group_message(
                        &task_state,
                        &task_group,
                        &task_text,
                        task_from.as_deref(),
                        &task_sender,
                        Some(progress),
                        &task_images,
                        task_mode.as_deref(),
                        task_thread,
                        &task_incoming,
                    ),
                ),
            )
            .await;
            match outcome {
                Ok(mut payload) => {
                    attach_new_dms(&task_state, &task_group.id, &turn_id, &mut payload);
                    let _ = tx.send(json!({ "__result": payload }));
                }
                Err(e) => {
                    // Drain this dispatch's DM registry entry even
                    // on failure so it cannot leak.
                    take_dispatch_dm_ids(&turn_id);
                    let _ = tx.send(json!({ "__error": e.message }));
                }
            }
        });
        let stream = futures_util::stream::unfold(rx, |mut rx| async {
            match rx.recv().await {
                Some(v) => {
                    if let Some(result) = v.get("__result") {
                        Some((Ok::<_, axum::Error>(sse_event("result", result)), rx))
                    } else if let Some(err) = v.get("__error") {
                        Some((Ok::<_, axum::Error>(sse_event("error", &json!({ "error": err }))), rx))
                    } else {
                        Some((Ok::<_, axum::Error>(sse_event("status", &v)), rx))
                    }
                }
                None => None,
            }
        });
        return Ok(Sse::new(stream).into_response());
    }

    // JSON path: wait for this dispatch's pool grant in the
    // handler (queued dispatches hold the request open, exactly
    // like a queued `/api/chat` turn holds its oneshot), then run
    // the dispatch under its per-turn cancel + turn-meta scopes.
    let _permit = state.pool.grant(ticket).await;
    let meta = crate::server::turn_pool::TurnMeta {
        turn_id: turn_id.clone(),
        seq: turn_seq,
        key: group_key.clone(),
    };
    let outcome = crate::harness::cancel::scope_turn_parallel(
        &group_key,
        &turn_id,
        crate::server::turn_pool::scope_turn_meta(
            meta,
            dispatch_group_message(
                &state,
                &group,
                &dispatch_text,
                from_bot_id.as_deref(),
                &sender_name,
                None,
                &images,
                mode.as_deref(),
                thread_incoming,
                &persisted.id,
            ),
        ),
    )
    .await;
    let mut payload = match outcome {
        Ok(p) => p,
        Err(e) => {
            take_dispatch_dm_ids(&turn_id);
            return Err(e);
        }
    };
    attach_new_dms(&state, &group.id, &turn_id, &mut payload);
    drop(_permit);
    Ok(Json(payload).into_response())
}

/// Per-dispatch DM registry (parallel-chat §2.7): DM ids created
/// while a group dispatch runs, keyed by the dispatch's `turn_id`.
/// `prepare_dm` records each new DM here when the current turn
/// belongs to a group dispatch; the group route drains the entry
/// when the dispatch lands and attaches exactly those DMs as
/// `new_dms`. This replaces the old `dm_before` snapshot diff,
/// which cannot attribute DMs when two dispatches of one group run
/// concurrently. Entries are drained on every dispatch exit path
/// (success and failure alike); a dispatch task dropped mid-flight
/// (client gone on the JSON path cannot happen — the handler owns
/// the dispatch; the SSE task is detached and always drains) is
/// the only theoretical leak, bounded by the DMs of one dispatch.
static DISPATCH_DM_IDS: std::sync::Mutex<
    Option<std::collections::HashMap<String, Vec<String>>>,
> = std::sync::Mutex::new(None);

/// Record one DM created under the dispatch identified by
/// `turn_id` (called from `prepare_dm`).
fn record_dispatch_dm(turn_id: &str, dm_id: &str) {
    let mut map = DISPATCH_DM_IDS.lock().unwrap_or_else(|p| p.into_inner());
    map.get_or_insert_with(std::collections::HashMap::new)
        .entry(turn_id.to_string())
        .or_default()
        .push(dm_id.to_string());
}

/// Drain the DM ids recorded for one dispatch.
fn take_dispatch_dm_ids(turn_id: &str) -> Vec<String> {
    let mut map = DISPATCH_DM_IDS.lock().unwrap_or_else(|p| p.into_inner());
    map.as_mut()
        .and_then(|m| m.remove(turn_id))
        .unwrap_or_default()
}

/// Add the DMs THIS dispatch created to the response payload as
/// `new_dms` — the bot-to-bot conversations this dispatch produced,
/// filtered by the dispatch's `turn_id` (parallel-chat §2.7), never
/// by a before/after snapshot.
fn attach_new_dms(
    state: &AppState,
    group_id: &str,
    turn_id: &str,
    payload: &mut Value,
) {
    let ids = take_dispatch_dm_ids(turn_id);
    let new_dms: Vec<Value> = state
        .storage
        .list_bot_dms(group_id)
        .into_iter()
        .filter(|d| ids.iter().any(|id| id == &d.id))
        .map(|d| serde_json::to_value(d).unwrap_or(Value::Null))
        .collect();
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("new_dms".to_string(), Value::Array(new_dms));
    }
}

/// Run the right flow for a group message: direct mentions, chief
/// triage, or the bot fan-out. `progress` (SSE path only) receives a
/// live event for every phase of every bot turn, plus handoffs.
#[allow(clippy::too_many_arguments)]
async fn dispatch_group_message(
    state: &AppState,
    group: &BotGroup,
    text: &str,
    from_bot_id: Option<&str>,
    sender_name: &str,
    progress: GroupProgress,
    images: &[crate::harness::types::MessageImage],
    mode: Option<&str>,
    thread_incoming: Option<String>,
    incoming_id: &str,
) -> Result<Value, ApiError> {
    // SUNSET (defense in depth): the internal dispatch entry refuses
    // too, so no present or future internal caller — routine,
    // trigger, initiative, bot tool — can post into a group even if
    // it bypasses the HTTP route. Every production caller chain that
    // used to write group messages (bot replies via `persist_reply`,
    // park notices, DM transcript markers) is rooted in this
    // dispatch, so closing it closes them all.
    if groups_read_only() {
        return Err(group_read_only_error());
    }
    match thread_incoming {
        Some(id) => {
            THREAD_REPLY_TO
                .scope(
                    id,
                    dispatch_group_message_inner(
                        state,
                        group,
                        text,
                        from_bot_id,
                        sender_name,
                        progress,
                        images,
                        mode,
                        Some(incoming_id),
                    ),
                )
                .await
        }
        None => {
            dispatch_group_message_inner(
                state,
                group,
                text,
                from_bot_id,
                sender_name,
                progress,
                images,
                mode,
                Some(incoming_id),
            )
            .await
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn dispatch_group_message_inner(
    state: &AppState,
    group: &BotGroup,
    text: &str,
    from_bot_id: Option<&str>,
    sender_name: &str,
    progress: GroupProgress,
    images: &[crate::harness::types::MessageImage],
    mode: Option<&str>,
    incoming_id: Option<&str>,
) -> Result<Value, ApiError> {
    // Classify the RAW message text before any wrapping (Phase 1 root
    // cause 2): task intent picks the work framing for this dispatch's
    // turns; social messages keep the existing framing untouched.
    let task_intent = group_task_intent(text);
    // The incoming message's id is passed in by the route, which
    // persisted it at intake. (It used to be read back as the log's
    // last entry — with parallel dispatches that races: a sibling
    // dispatch's message may land after this one, and this dispatch
    // would exclude the WRONG message from its history blocks.)
    let incoming_id: Option<String> = incoming_id.map(str::to_string);
    if from_bot_id.is_none() {
        // Direct @mentions bypass chief triage: the tagged bots reply
        // straight to the user. Unknown @names
        // are ignored — the chief handles the message normally instead.
        let roster_pairs: Vec<(String, String)> = group
            .bot_ids
            .iter()
            .filter_map(|id| state.storage.get_bot(id))
            .map(|b| (b.id.clone(), b.name.clone()))
            .collect();
        let mentioned = crate::groups::parse_mentions(text, &roster_pairs);
        if !mentioned.is_empty() {
            return mentioned_flow(
                state,
                group,
                text,
                &mentioned,
                task_intent,
                incoming_id.as_deref(),
                progress,
                images,
                mode,
            )
            .await;
        }
        return chief_triage_flow(
            state,
            group,
            text,
            task_intent,
            incoming_id.as_deref(),
            progress,
            images,
            mode,
        )
        .await;
    }

    // Legacy fan-out: a member bot spoke; every other member replies in
    // group order, each seeing the roster so it can hand off.
    let chief_id = crate::storage::BotGroupStore::effective_chief(&group).unwrap_or_default();
    let roster = build_roster(&state, &group, &chief_id);
    let mut replies = Vec::new();
    // Dedupe + cap for this dispatch (A2-W3-05): a bot that already
    // took a turn (main loop or handoff) is not run again, and the
    // number of handoff turns is capped.
    let mut ran: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut handoff_count: usize = 0;
    for bot_id in group.bot_ids.iter().filter(|id| Some(id.as_str()) != from_bot_id) {
        if crate::harness::cancel::is_cancelled() {
            break;
        }
        if ran.contains(bot_id) {
            continue; // already answered this message via a handoff turn
        }
        let bot = match state.storage.get_bot(bot_id) {
            Some(b) => b,
            None => {
                let err =
                    ApiError::not_found(format!("unknown bot_id: '{bot_id}'"));
                replies.push(failed_reply(bot_id, bot_id, &err));
                continue;
            }
        };
        let fan_ctx = match resolve_bot_context(&state, Some(bot_id), Some(text)) {
            Ok(v) => v,
            Err(e) => {
                replies.push(failed_reply(&bot.id, &bot.name, &e));
                continue;
            }
        };
        let base_prompt = fan_ctx.system_prompt;
        let mut system = specialist_group_prompt(
            &bot.name,
            &group.name,
            &roster,
            base_prompt.as_deref().unwrap_or(""),
        );
        if task_intent {
            system.push_str("\n\n");
            system.push_str(GROUP_WORK_RULE);
        }
        let system_prompt = Some(system);
        // Multilingual: resolve reply language (text detection; no metadata for group)
        let lang = crate::server::language::resolve_language(&text, None);
        let lang_rule = crate::server::language::language_directive(lang.as_deref());
        // Task turns drop the social PERSONALITY_RULE framing; social
        // turns keep the prompt byte-identical to before.
        let framing = if task_intent { "" } else { PERSONALITY_RULE };
        let context = group_context_prefix(state, &group.id, &bot.id, incoming_id.as_deref());
        let prompt = format!(
            "{context}You are chatting in the group \"{}\". {} says:\n\n{}\n\nReply as yourself, naturally and in character.\n\n{}\n\n{}",
            group.name, sender_name, text, framing, lang_rule
        );
        ran.insert(bot.id.clone());
        let (raw, trace) = match with_dm_scope_origin(&state, &group, &bot.id, &bot.name, None, Some(text.to_string()), DmStrength::Inferred, async {
            run_group_bot_turn(&state, &group.id, &bot, prompt, system_prompt, fan_ctx.tool_index_at, progress.clone(), images, mode).await
        })
        .await
        {
            Ok(v) => v,
            Err(e) => {
                replies.push(failed_reply(&bot.id, &bot.name, &e));
                continue;
            }
        };
        // One level of handoff: a replier may delegate to a teammate.
        let handoffs = parse_handoffs(&raw);
        let visible = strip_handoff_lines(&raw);
        replies.push(persist_reply(&state, &group.id, &bot, &visible, trace.finish())?);
        let roster_pairs: Vec<(String, String)> = group
            .bot_ids
            .iter()
            .filter_map(|id| state.storage.get_bot(id))
            .map(|b| (b.id.clone(), b.name.clone()))
            .collect();
        for h in handoffs {
            let Some(target_id) = resolve_handoff_target_for_actor(
                &h.target_name,
                &roster_pairs,
                Some(&bot.id),
            ) else {
                log_unresolved_handoff(&h.target_name, &roster_pairs);
                continue;
            };
            {
                if target_id == bot.id {
                    continue; // never hand off to yourself
                }
                if ran.contains(&target_id) || handoff_count >= MAX_SPECIALIST_TURNS {
                    continue;
                }
                emit_group_event(
                    &progress,
                    json!({ "phase": "handoff", "bot_id": bot.id, "bot_name": bot.name,
                            "detail": format!("{} -> {}", bot.name, h.target_name) }),
                );
                ran.insert(target_id.clone());
                handoff_count += 1;
                match invoke_handoff(
                    &state, &group, &chief_id, &target_id, &h.task, &bot.name, incoming_id.as_deref(), progress.clone(), images, mode, TurnFraming::Work, DmRoot::inferred(text),
                )
                .await
                {
                    Ok((rj, _)) => replies.push(rj),
                    Err(e) => {
                        let name = state
                            .storage
                            .get_bot(&target_id)
                            .map(|b| b.name.clone())
                            .unwrap_or_else(|| target_id.clone());
                        replies.push(failed_reply(&target_id, &name, &e));
                    }
                }
            }
        }
    }
    Ok(json!({ "ok": true, "replies": replies }))
}

/// Direct-mention flow: the user tagged one or more bots with `@name`.
/// Each mentioned bot replies straight to the user (no chief triage:
/// "@ one Bot when that teammate owns the request"). Replies come
/// back in mention order.
async fn mentioned_flow(
    state: &AppState,
    group: &BotGroup,
    text: &str,
    mentioned_ids: &[String],
    task_intent: bool,
    exclude_msg_id: Option<&str>,
    progress: GroupProgress,
    images: &[crate::harness::types::MessageImage],
    mode: Option<&str>,
) -> Result<Value, ApiError> {
    use crate::storage::BotGroupStore;

    let chief_id = BotGroupStore::effective_chief(group).unwrap_or_default();
    let roster = build_roster(state, group, &chief_id);
    // Bite 3: the mentioned flow carries the same first-turn disease
    // as the chief flow (a small "@An API nào…?" ask got the full
    // work machinery) through the same mechanism — the work framing
    // on the mentioned bot's own turn and on its onward handoffs —
    // so the same shape classifier picks the framing here.
    let first_light = first_turn_light_shape(text);
    let mut replies = Vec::new();
    // Dedupe + cap for handoff targets in this dispatch (A2-W3-05).
    let mut invoked: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut handoff_count: usize = 0;
    for target_id in mentioned_ids {
        if crate::harness::cancel::is_cancelled() {
            break;
        }
        let bot = match state.storage.get_bot(target_id) {
            Some(b) => b,
            None => {
                let err =
                    ApiError::not_found(format!("unknown bot_id: '{target_id}'"));
                replies.push(failed_reply(target_id, target_id, &err));
                continue;
            }
        };
        let mention_ctx = match resolve_bot_context(state, Some(&bot.id), Some(text)) {
            Ok(v) => v,
            Err(e) => {
                replies.push(failed_reply(&bot.id, &bot.name, &e));
                continue;
            }
        };
        let base_prompt = mention_ctx.system_prompt;
        let mut system = crate::groups::specialist_group_prompt(
            &bot.name,
            &group.name,
            &roster,
            base_prompt.as_deref().unwrap_or(""),
        );
        if task_intent {
            system.push_str("\n\n");
            system.push_str(if first_light {
                GROUP_FIRST_LIGHT_RULE
            } else {
                GROUP_WORK_RULE
            });
        }
        let system_prompt = Some(system);
        // Multilingual: resolve reply language (text detection; no metadata for group)
        let lang = crate::server::language::resolve_language(&text, None);
        let lang_rule = crate::server::language::language_directive(lang.as_deref());
        let context = group_context_prefix(state, &group.id, &bot.id, exclude_msg_id);
        // Task flavour: NO social PERSONALITY_RULE and no bare
        // "answer them directly" line (together they suppressed tool
        // use and handoffs — Phase 1 root cause 2). Social flavour
        // keeps the historical prompt byte-identical.
        let prompt = if task_intent {
            let mode_ref = if first_light { "LIGHT TASK" } else { "WORK MODE" };
            format!(
                "{context}You are chatting in the group \"{}\". The user mentioned you directly (@{}):\n\n{}\n\nThis is a work request addressed to you: treat it as a task and start on it now (see {mode_ref} in your instructions) — use your tools and hand off parts that fit a teammate; do not answer with small talk.\n\n{}",
                group.name, bot.name, text, lang_rule
            )
        } else {
            format!(
                "{context}You are chatting in the group \"{}\". The user mentioned you directly (@{}):\n\n{}\n\nThey asked you specifically, so answer them directly as yourself.\n\n{}\n\n{}",
                group.name, bot.name, text, PERSONALITY_RULE, lang_rule
            )
        };
        let (raw, trace) = match with_dm_scope_origin(state, group, &bot.id, &bot.name, None, Some(text.to_string()), DmStrength::OwnerInstructed, async {
            run_group_bot_turn(state, &group.id, &bot, prompt, system_prompt, mention_ctx.tool_index_at, progress.clone(), images, mode).await
        })
        .await
        {
            Ok(v) => v,
            Err(e) => {
                replies.push(failed_reply(&bot.id, &bot.name, &e));
                continue;
            }
        };
        // A mentioned bot may still hand off to a teammate (one level).
        let handoffs = crate::groups::parse_handoffs(&raw);
        let visible = crate::groups::strip_handoff_lines(&raw);
        replies.push(persist_reply(state, &group.id, &bot, &visible, trace.finish())?);
        let roster_pairs: Vec<(String, String)> = group
            .bot_ids
            .iter()
            .filter_map(|id| state.storage.get_bot(id))
            .map(|b| (b.id.clone(), b.name.clone()))
            .collect();
        for h in handoffs {
            let Some(handoff_id) = crate::groups::resolve_handoff_target_for_actor(
                &h.target_name,
                &roster_pairs,
                Some(&bot.id),
            ) else {
                log_unresolved_handoff(&h.target_name, &roster_pairs);
                continue;
            };
            {
                if handoff_id == bot.id || mentioned_ids.contains(&handoff_id) {
                    continue; // never hand off to yourself or an already-replying bot
                }
                if invoked.contains(&handoff_id) || handoff_count >= MAX_SPECIALIST_TURNS {
                    continue;
                }
                emit_group_event(
                    &progress,
                    json!({ "phase": "handoff", "bot_id": bot.id, "bot_name": bot.name,
                            "detail": format!("{} -> {}", bot.name, h.target_name) }),
                );
                invoked.insert(handoff_id.clone());
                handoff_count += 1;
                match invoke_handoff(
                    state, group, &chief_id, &handoff_id, &h.task, &bot.name, exclude_msg_id, progress.clone(), images, mode, if first_light { TurnFraming::LightFirst } else { TurnFraming::Work }, DmRoot::owner(text),
                )
                .await
                {
                    Ok((rj, _)) => replies.push(rj),
                    Err(e) => {
                        let name = state
                            .storage
                            .get_bot(&handoff_id)
                            .map(|b| b.name.clone())
                            .unwrap_or_else(|| handoff_id.clone());
                        replies.push(failed_reply(&handoff_id, &name, &e));
                    }
                }
            }
        }
    }
    Ok(json!({ "ok": true, "replies": replies, "mentioned": mentioned_ids }))
}

/// Chief-of-Staff triage for a user message:
/// chief analyzes → delegates via handoffs → specialists run →
/// chief synthesizes the final answer.
async fn chief_triage_flow(
    state: &AppState,
    group: &BotGroup,
    text: &str,
    task_intent: bool,
    exclude_msg_id: Option<&str>,
    progress: GroupProgress,
    images: &[crate::harness::types::MessageImage],
    mode: Option<&str>,
) -> Result<Value, ApiError> {
    use crate::storage::BotGroupStore;

    let chief_id = BotGroupStore::effective_chief(group)
        .ok_or_else(|| ApiError::bad_request("group has no bots to answer"))?;
    let chief = state
        .storage
        .get_bot(&chief_id)
        .ok_or_else(|| ApiError::not_found(format!("unknown bot_id: '{chief_id}'")))?;
    let roster = build_roster(state, group, &chief_id);
    let roster_pairs: Vec<(String, String)> = group
        .bot_ids
        .iter()
        .filter_map(|id| state.storage.get_bot(id))
        .map(|b| (b.id.clone(), b.name.clone()))
        .collect();

    // 1. Chief triage turn.
    let chief_ctx = resolve_bot_context(state, Some(&chief.id), Some(text))?;
    let base_prompt = chief_ctx.system_prompt;
    let mut chief_prompt = chief_system_prompt(
        &chief.name,
        &group.name,
        &roster,
        base_prompt.as_deref().unwrap_or(""),
    );
    if task_intent {
        chief_prompt.push_str("\n\n");
        chief_prompt.push_str(GROUP_WORK_RULE);
    }
    // Proportionality (Bite 3): a small fresh ask (shape-classified
    // below, the same classifier that frames the delegations) earns
    // a small triage too — the note rides after the work framing so
    // the chief delegates the one-liner directly instead of opening
    // the plan ceremony on it.
    let first_light = first_turn_light_shape(text);
    if first_light {
        chief_prompt.push_str("\n\n");
        chief_prompt.push_str(GROUP_FIRST_LIGHT_TRIAGE);
    }
    // Social gate (battery (g)): a positively-identified conversation
    // / opinion message gets a conversational chief reply — the
    // CONVERSATION MODE framing here, and below, any handoff the
    // triage still emits is dropped instead of executed. Before this,
    // the classifier only changed framing: the chief delegated an
    // opinion question to the researcher as a live assignment and
    // the unconditional synthesis closed it as a formal report.
    let social_turn = group_social_intent(text);
    if social_turn {
        chief_prompt.push_str("\n\n");
        chief_prompt.push_str(GROUP_SOCIAL_RULE);
    }
    let chief_context = group_context_prefix(state, &group.id, &chief.id, exclude_msg_id);
    let (triage_raw, triage_trace) = with_dm_scope_origin(state, group, &chief.id, &chief.name, None, Some(text.to_string()), DmStrength::OwnerInstructed, async {
        run_group_bot_turn(
            state,
            &group.id,
            &chief,
            format!("{chief_context}The user says in group \"{}\":\n\n{}\n\nTriage this now.", group.name, text),
            Some(chief_prompt),
            chief_ctx.tool_index_at,
            progress.clone(),
            images,
            mode,
        )
        .await
    })
    .await?;
    let parsed_handoffs = parse_handoffs(&triage_raw);
    let handoffs = if social_turn {
        // Conversation is not an assignment: never execute a
        // delegation a social triage still emits. The markers are
        // stripped from the chief's visible reply as usual, the
        // specialists never run (no tool calls, no plan, no work
        // product), and with no specialist results the synthesis
        // step below is skipped by construction.
        if !parsed_handoffs.is_empty() {
            eprintln!(
                "[boom-core] group chief: dropping {} handoff(s) on a social/conversation turn — chat is not delegated",
                parsed_handoffs.len()
            );
        }
        Vec::new()
    } else {
        parsed_handoffs
    };
    let chief_visible = strip_handoff_lines(&triage_raw);

    // 2. Delegate to specialists (dedupe targets, skip self-handoff).
    //    Specialists may hand off in turn (the specialist prompt promises
    //    [HANDOFF:@name] works): those nested directives run as ONE extra
    //    wave below. Wave-2 handoffs themselves are not executed — the
    //    chain stops at two waves, so delegation cannot loop. (Live
    //    failure 2026-10-27: nested handoffs were parsed then dropped, so
    //    a specialist's onward delegation silently never ran.)
    let mut seen_targets = std::collections::HashSet::new();
    let mut replies = Vec::new();
    let mut specialist_results: Vec<(String, String)> = Vec::new();
    let mut nested_handoffs: Vec<(crate::groups::Handoff, String, String)> = Vec::new();
    // Proportionality (battery (f)): a follow-up-shaped message
    // delegated to a bot that ALREADY authored work in this group is
    // a light revision of that bot's artifact — its turn runs with
    // the light framing, and a single light contribution is not
    // re-synthesized by the chief afterwards.
    // Proportionality (Bite 3): a small FIRST-turn ask (short, with
    // a lookup leg, no substantial marker — `first_light`, computed
    // at the triage prompt above) frames EVERY delegation of this
    // dispatch LightFirst: the research leg answers with the finding
    // plus key facts instead of a survey, and no leg opens a plan.
    // The framings are exclusive per target — a follow-up revision
    // of the target's own artifact wins over the fresh-ask shape —
    // and only LightFollowup feeds the synthesis-skip gate below.
    let followup = followup_shape(text);
    let prior_authors: std::collections::HashSet<String> = state
        .storage
        .list_bot_group_messages(&group.id)
        .into_iter()
        .filter(|m| Some(m.id.as_str()) != exclude_msg_id)
        .map(|m| m.bot_id)
        .filter(|id| !id.is_empty() && id != DM_TRANSCRIPT_MARKER)
        .collect();
    let mut light_targets = std::collections::HashSet::new();
    for h in &handoffs {
        let Some(target_id) =
            resolve_handoff_target_for_actor(&h.target_name, &roster_pairs, Some(&chief.id))
        else {
            // Unknown @name — ignore rather than fail the turn, but
            // log it: the marker is stripped from the visible reply,
            // so without this line the delegation vanishes silently.
            log_unresolved_handoff(&h.target_name, &roster_pairs);
            continue;
        };
        if target_id == chief.id || !seen_targets.insert(target_id.clone()) {
            continue;
        }
        emit_group_event(
            &progress,
            json!({ "phase": "handoff", "bot_id": chief.id, "bot_name": chief.name,
                    "detail": format!("{} -> {}", chief.name, h.target_name) }),
        );
        let framing = if followup && prior_authors.contains(&target_id) {
            TurnFraming::LightFollowup
        } else if first_light {
            TurnFraming::LightFirst
        } else {
            TurnFraming::Work
        };
        if framing == TurnFraming::LightFollowup {
            light_targets.insert(target_id.clone());
        }
        let (rj, nested) = match invoke_handoff(
            state, group, &chief_id, &target_id, &h.task, "user", exclude_msg_id, progress.clone(), images, mode, framing, DmRoot::owner(text),
        )
        .await
        {
            Ok(v) => v,
            Err(e) => {
                // Per-bot failure isolation (A2-W3-06): record the
                // failure in replies and in specialist_results so
                // the synthesis prompt honestly shows it, then
                // continue with the remaining specialists.
                let target_name = state
                    .storage
                    .get_bot(&target_id)
                    .map(|b| b.name.clone())
                    .unwrap_or_else(|| h.target_name.clone());
                specialist_results.push((
                    target_name.clone(),
                    format!("(failed to reply: {})", e.message()),
                ));
                replies.push(failed_reply(&target_id, &target_name, &e));
                continue;
            }
        };
        if let (Some(name), Some(reply)) = (
            rj.get("bot_name").and_then(|v| v.as_str()),
            rj.get("reply").and_then(|v| v.as_str()),
        ) {
            specialist_results.push((name.to_string(), reply.to_string()));
            nested_handoffs.extend(
                nested
                    .into_iter()
                    .map(|n| (n, target_id.clone(), name.to_string())),
            );
        }
        replies.push(rj);
    }

    // 2b. Nested wave: execute the specialists' own handoffs, one extra
    //     level. Targets that already ran a turn, the chief, and unknown
    //     names are skipped (a bot that already reported is not re-run);
    //     the synthesis coverage rule backstops any part still missing.
    for (h, from_id, from_name) in &nested_handoffs {
        if specialist_results.len() >= MAX_SPECIALIST_TURNS {
            break;
        }
        let Some(target_id) =
            resolve_handoff_target_for_actor(&h.target_name, &roster_pairs, Some(from_id))
        else {
            log_unresolved_handoff(&h.target_name, &roster_pairs);
            continue;
        };
        if target_id == chief.id || !seen_targets.insert(target_id.clone()) {
            continue;
        }
        emit_group_event(
            &progress,
            json!({ "phase": "handoff", "bot_id": from_id, "bot_name": from_name,
                    "detail": format!("{} -> {}", from_name, h.target_name) }),
        );
        let framing = if followup && prior_authors.contains(&target_id) {
            TurnFraming::LightFollowup
        } else if first_light {
            TurnFraming::LightFirst
        } else {
            TurnFraming::Work
        };
        if framing == TurnFraming::LightFollowup {
            light_targets.insert(target_id.clone());
        }
        let (rj, _deeper) = match invoke_handoff(
            state, group, &chief_id, &target_id, &h.task, from_name, exclude_msg_id, progress.clone(), images, mode, framing, DmRoot::owner(text),
        )
        .await
        {
            Ok(v) => v,
            Err(e) => {
                let target_name = state
                    .storage
                    .get_bot(&target_id)
                    .map(|b| b.name.clone())
                    .unwrap_or_else(|| h.target_name.clone());
                specialist_results.push((
                    target_name.clone(),
                    format!("(failed to reply: {})", e.message()),
                ));
                replies.push(failed_reply(&target_id, &target_name, &e));
                continue;
            }
        };
        if let (Some(name), Some(reply)) = (
            rj.get("bot_name").and_then(|v| v.as_str()),
            rj.get("reply").and_then(|v| v.as_str()),
        ) {
            specialist_results.push((name.to_string(), reply.to_string()));
        }
        replies.push(rj);
    }

    // 3. Final answer: synthesize when specialists ran, else the chief's
    //    own (stripped) reply — with ONE proportionality exception
    //    (battery (f)): exactly one specialist contribution, produced
    //    on a light follow-up turn, with no failure to explain and no
    //    explicit synthesis ask, IS the final answer: the chief runs
    //    no synthesis turn and persists no duplicate summary (the
    //    baseline restated a one-line slogan revision as a 1,721-char
    //    synthesis). Synthesis still fires whenever it adds
    //    something: ≥2 contributions to consolidate, an explicit
    //    chốt/tổng hợp/kết luận ask, a failure to account for, or any
    //    ordinary (non-follow-up) delegation — the (e)/(j) paths.
    //    A fresh delegation that is NOT skipped still gets its chief
    //    closing, but its SHAPE is chosen by `synthesis_shape`
    //    (Bite 2): a single specialist's substantial sealed answer
    //    earns a short pointer closing instead of a full
    //    re-presentation; multi-contributor turns, failures and
    //    explicit asks keep the full synthesis. A Bite 3 LightFirst
    //    delegation is a fresh delegation for this section: it is
    //    never skipped here (only LightFollowup feeds `light_targets`)
    //    and its closing follows the same Bite 2 shape rules.
    //    Trace rule (persist-design §3.4 #6):
    //    no delegation → the triage trace alone, `synthesis = false`;
    //    delegation → `merge(triage, synthesis)` with
    //    `synthesis = true` (the live chief buffer also spans both
    //    turns, and the triage plan is the real coordination plan).
    let has_failure = specialist_results
        .iter()
        .any(|(_, reply)| reply.starts_with("(failed to reply:"));
    let explicit_ask = explicit_synthesis_ask(text);
    let skip_synthesis = specialist_results.len() == 1
        && light_targets.len() == 1
        && !has_failure
        && !explicit_ask;
    if skip_synthesis {
        // The specialist's persisted reply is the answer; no chief
        // message is persisted for this dispatch at all (the triage
        // text was routing, not an answer — exactly as in the
        // synthesis path, where it is never persisted separately).
        return Ok(json!({
            "ok": true,
            "chief_id": chief.id,
            "chief_name": chief.name,
            "chief_reply": "",
            "replies": replies,
            "delegated": true,
        }));
    }
    let (final_answer, chief_meta) = if specialist_results.is_empty() {
        (chief_visible.clone(), triage_trace.finish())
    } else {
        let results_text = specialist_results
            .iter()
            .map(|(name, reply)| format!("--- {name} ---\n{reply}"))
            .collect::<Vec<_>>()
            .join("\n\n");
        // Synthesis failure falls back to the chief's triage visible
        // text (A2-W3-06) instead of aborting the whole dispatch.
        // The owner's original request stays the query here too:
        // the synthesis turn is still the chief answering THAT ask,
        // so its lessons rank against the ask, not the results dump.
        match resolve_bot_context(state, Some(&chief.id), Some(text)) {
            Err(_) => (chief_visible.clone(), triage_trace.finish()),
            Ok(synth_ctx) => {
                let base_prompt = synth_ctx.system_prompt;
                let shape = synthesis_shape(&specialist_results, has_failure, explicit_ask);
                let synth_prompt =
                    synthesis_prompt(&group.name, text, &results_text, shape);
                match with_dm_scope_origin(state, group, &chief.id, &chief.name, None, Some(text.to_string()), DmStrength::OwnerInstructed, async {
                    run_group_bot_turn(
                        state,
                        &group.id,
                        &chief,
                        synth_prompt,
                        base_prompt,
                        synth_ctx.tool_index_at,
                        progress.clone(),
                        images,
                        mode,
                    )
                    .await
                })
                .await
                {
                    Ok((synth_reply, synth_trace)) => {
                        let mut merged = triage_trace;
                        merged.merge(synth_trace);
                        let mut meta = merged.finish();
                        meta.synthesis = true;
                        (synth_reply, meta)
                    }
                    Err(_) => (chief_visible.clone(), triage_trace.finish()),
                }
            }
        }
    };
    // The payload's `chief_reply` must be the PERSISTED (sanitized +
    // shielded) text, not the raw `final_answer`: `persist_reply`
    // withholds a known secret, and echoing the raw answer here
    // would leak it to the client even though the group log is clean
    // (audit F2).
    let chief_json = persist_reply(state, &group.id, &chief, &final_answer, chief_meta)?;
    let chief_reply = chief_json
        .get("reply")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();

    Ok(json!({
        "ok": true,
        "chief_id": chief.id,
        "chief_name": chief.name,
        "chief_reply": chief_reply,
        "replies": replies,
        "delegated": !specialist_results.is_empty(),
    }))
}

/// `PUT /api/bot-groups/{id}/chief` — body `{bot_id}` → 200
/// `{ok: true, group}`. Designates the Chief-of-Staff bot. Missing group →
/// 404, unknown bot or non-member → 404, missing `bot_id` → 400.
pub async fn set_group_chief(
    State(state): State<AppState>,
    Path(group_id): Path<String>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    // SUNSET: the chief is frozen with the rest of the group's state.
    if groups_read_only() {
        return Err(group_read_only_error());
    }
    let bot_id = match body.get("bot_id").and_then(|v| v.as_str()) {
        Some(id) if !id.trim().is_empty() => id.trim().to_string(),
        _ => return Err(ApiError::bad_request("bot_id is required")),
    };
    match state.storage.set_group_chief(&group_id, &bot_id) {
        Ok(group) => Ok(Json(json!({ "ok": true, "group": group }))),
        Err(e) => Err(storage_error(e)),
    }
}

/// `POST /api/bot-groups/{id}/messages/{msg_id}/reactions` —
/// body `{emoji}` → toggles the emoji reaction on the message and returns
/// 200 `{ok: true, reactions: [...]}`. The message must belong to the
/// group; unknown message → 404, blank emoji → 400. Single-user semantics:
/// toggling an existing reaction removes it.
pub async fn toggle_message_reaction(
    State(state): State<AppState>,
    Path((group_id, msg_id)): Path<(String, String)>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    // SUNSET: a reaction is a post into the group — frozen like the rest.
    if groups_read_only() {
        return Err(group_read_only_error());
    }
    let emoji = match body.get("emoji").and_then(|v| v.as_str()) {
        Some(e) if !e.trim().is_empty() => e.trim().to_string(),
        _ => return Err(ApiError::bad_request("emoji is required")),
    };
    // Keep reactions small and safe: one grapheme-ish token, no control chars.
    if emoji.chars().count() > 8 || emoji.chars().any(|c| c.is_control()) {
        return Err(ApiError::bad_request("invalid emoji"));
    }
    // Verify the group exists first (unknown group → 404, not silent ok).
    state
        .storage
        .get_bot_group(&group_id)
        .ok_or_else(|| ApiError::not_found(format!("bot group not found: '{group_id}'")))?;
    // And that the message belongs to this group (no cross-group poking).
    let messages = state.storage.list_bot_group_messages(&group_id);
    if !messages.iter().any(|m| m.id == msg_id) {
        return Err(ApiError::not_found(format!(
            "message '{msg_id}' not found in group '{group_id}'"
        )));
    }
    match state.storage.toggle_group_message_reaction(&msg_id, &emoji) {
        Ok(reactions) => Ok(Json(json!({ "ok": true, "reactions": reactions }))),
        Err(e) => Err(storage_error(e)),
    }
}

/// How many of a group's newest messages "Continue with a Bot"
/// carries into the 1:1 DM as seeded context.
const CONTINUE_CARRY_LIMIT: usize = 10;

/// First line of the context message Continue seeds into a DM:
/// `[group-continue:<group_id>]`. Doubles as the idempotency mark —
/// a DM session already carrying a message with this prefix for this
/// group is never seeded twice.
fn continue_seed_marker(group_id: &str) -> String {
    format!("[group-continue:{group_id}]")
}

/// Render the ONE context message Continue seeds into a DM: a clear
/// frame (this is carried-over context from a now-read-only group,
/// not a new instruction) followed by the carried messages in
/// chronological order, one per line, each attributed to its speaker
/// ("Bạn" for the owner, the bot's name otherwise). Only group
/// messages are rendered — by construction every group message was
/// visible to every member, so nothing crosses the per-bot isolation
/// boundary; coordination rows (DM / park markers) and empty texts
/// are transcript furniture and stay behind.
fn continue_seed_text(group: &BotGroup, bot_name: &str, carried: &[&BotGroupMessage]) -> String {
    let mut out = format!(
        "{}\nNgữ cảnh mang sang từ group \"{}\": group này đã chuyển sang chế độ chỉ đọc, \
         và cuộc trò chuyện tiếp tục tại đây — trong chat 1:1 giữa Bạn và {}. \
         Dưới đây là {} tin nhắn cuối của group, theo thứ tự thời gian:",
        continue_seed_marker(&group.id),
        group.name,
        bot_name,
        carried.len(),
    );
    for m in carried {
        let speaker = if m.bot_id.is_empty() { "Bạn" } else { m.bot_name.as_str() };
        out.push_str(&format!("\n{speaker}: {}", m.text.trim()));
    }
    out
}

/// `POST /api/bot-groups/{id}/continue` — body `{bot_id}` → 200
/// `{ok: true, session_id, bot_id, group_id, carried}`.
///
/// "Continue with a Bot" (group sunset): opens the owner's existing
/// 1:1 DM with one member bot — the canonical DM session
/// `botmsg_<bot_id>`, the exact session `/api/bots/{id}/message` and
/// `/api/chat` use, never a new format — and, the first time only,
/// seeds it with ONE system context message carrying the group's
/// last [`CONTINUE_CARRY_LIMIT`] messages (see
/// [`continue_seed_text`]). Calling it again for the same bot and
/// group re-opens the same DM and seeds nothing (`carried: 0`).
///
/// Unknown group → 404; missing `bot_id` → 400; a bot that is not a
/// member of the group → 400 (carrying group context to an outsider
/// would break per-bot isolation).
pub async fn continue_bot_group(
    State(state): State<AppState>,
    Path(group_id): Path<String>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    let bot_id = match body.get("bot_id").and_then(|v| v.as_str()) {
        Some(id) if !id.trim().is_empty() => id.trim().to_string(),
        _ => return Err(ApiError::bad_request("bot_id is required")),
    };
    let group = state
        .storage
        .get_bot_group(&group_id)
        .ok_or_else(|| ApiError::not_found(format!("bot group not found: '{group_id}'")))?;
    if !group.bot_ids.iter().any(|b| b == &bot_id) {
        return Err(ApiError::bad_request(format!(
            "bot '{bot_id}' is not a member of group '{group_id}'"
        )));
    }
    let bot = state
        .storage
        .get_bot(&bot_id)
        .ok_or_else(|| ApiError::not_found(format!("unknown bot_id: '{bot_id}'")))?;

    // Find-or-create the DM session: `touch_session` creates the row
    // when missing and is a no-op bump when the DM already exists.
    let session_id = format!("botmsg_{bot_id}");
    state.storage.touch_session(&session_id);

    let marker = continue_seed_marker(&group_id);
    let already_seeded = state
        .storage
        .list_session_messages(&session_id)
        .iter()
        .any(|m| m.content.starts_with(&marker));
    let mut carried = 0usize;
    if !already_seeded {
        let messages = state.storage.list_bot_group_messages(&group_id);
        let visible: Vec<&BotGroupMessage> = messages
            .iter()
            .filter(|m| {
                m.bot_id != DM_TRANSCRIPT_MARKER
                    && m.bot_id != PARK_TRANSCRIPT_MARKER
                    && !m.text.trim().is_empty()
            })
            .collect();
        let tail: Vec<&BotGroupMessage> = visible
            .iter()
            .skip(visible.len().saturating_sub(CONTINUE_CARRY_LIMIT))
            .copied()
            .collect();
        carried = tail.len();
        let seed = continue_seed_text(&group, &bot.name, &tail);
        state.storage.append_session_message(&session_id, "system", &seed);
    }
    Ok(Json(json!({
        "ok": true,
        "session_id": session_id,
        "bot_id": bot_id,
        "group_id": group_id,
        "carried": carried,
    })))
}

/// `POST /api/bot-groups/{id}/hidden` — body `{hidden: bool}` → 200
/// `{ok: true, group}`. Sidebar visibility for a read-only group
/// (group sunset): hiding removes the group from the client's list
/// WITHOUT deleting any of its data, and un-hiding brings it back.
/// This is deliberately NOT sunset-frozen — it is the owner's way of
/// tidying up after the sunset. `GET /api/bot-groups` still returns
/// hidden groups (with `hidden: true`); clients filter. Missing
/// group → 404, non-boolean `hidden` → 400.
pub async fn set_bot_group_hidden(
    State(state): State<AppState>,
    Path(group_id): Path<String>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    let hidden = match body.get("hidden") {
        Some(Value::Bool(b)) => *b,
        _ => return Err(ApiError::bad_request("hidden must be a boolean")),
    };
    match state.storage.set_bot_group_hidden(&group_id, hidden) {
        Ok(group) => Ok(Json(json!({ "ok": true, "group": group }))),
        Err(e) => Err(storage_error(e)),
    }
}

/// `GET /api/bot-groups/{id}/dms` → 200 `{ok: true, dms: [...]}`.
/// Group DMs, oldest first. Missing group → 404.
pub async fn list_group_dms(
    State(state): State<AppState>,
    Path(group_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    state
        .storage
        .get_bot_group(&group_id)
        .ok_or_else(|| ApiError::not_found(format!("bot group not found: '{group_id}'")))?;
    let dms = state.storage.list_bot_dms(&group_id);
    Ok(Json(json!({ "ok": true, "dms": dms })))
}

/// `GET /api/bot-dms` → 200 `{ok: true, dms: [...]}`.
/// Global DM inbox (DMs where the bots share no group), oldest first.
pub async fn list_global_dms(State(state): State<AppState>) -> Json<Value> {
    let dms = state.storage.list_global_dms();
    Json(json!({ "ok": true, "dms": dms }))
}

/// `GET /api/settings/messaging-between-bots` →
/// 200 `{ok: true, enabled: bool}`. Admin kill switch for bot-to-bot DMs.
/// Default ON.
pub async fn get_messaging_between_bots(State(state): State<AppState>) -> Json<Value> {
    Json(json!({
        "ok": true,
        "enabled": state.storage.messaging_between_bots(),
    }))
}

/// `PUT /api/settings/messaging-between-bots` — body `{enabled: bool}` →
/// 200 `{ok: true, enabled}`. Toggles the admin kill switch. When OFF,
/// the `dm_bot` tool is disabled.
pub async fn set_messaging_between_bots(
    State(state): State<AppState>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    let enabled = match body.get("enabled") {
        Some(Value::Bool(b)) => *b,
        _ => return Err(ApiError::bad_request("enabled must be a boolean")),
    };
    // Persist via kv. SqliteStorage reads `settings.messaging_between_bots`.
    // For the trait object we go through a dedicated path: the storage
    // backends expose this via their own APIs; here we use the kv store
    // through a downcast-free approach — write via a settings helper.
    set_messaging_between_bots_kv(&state, enabled)?;
    Ok(Json(json!({ "ok": true, "enabled": enabled })))
}

/// Write the kill-switch value via the Storage trait.
fn set_messaging_between_bots_kv(state: &AppState, enabled: bool) -> Result<(), ApiError> {
    state
        .storage
        .set_messaging_between_bots(enabled)
        .map_err(|e| match e {
            StorageError::NotFound(msg) => ApiError::not_found(msg),
            StorageError::Invalid(msg) => ApiError::bad_request(msg),
            StorageError::Internal(_) => {
                ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "storage failed")
            }
        })
}

/// The shared GET/PUT response shape for the auto-location routes:
/// `{ok: true, enabled: bool, auto: <record> | null,
/// location_watch_active: bool}`. `location_watch_active` tells
/// the desktop shell whether any location routine is currently
/// watching (an enabled, unpaused `location` job exists), so the
/// shell only feeds position reports while a routine needs them.
fn user_location_auto_payload(state: &AppState) -> Value {
    let location_watch_active = crate::tools::cron::list_jobs_at(
        &crate::server::state::boom_home_dir(),
        None,
    )
    .iter()
    .any(|j| {
        j.enabled
            && !j.paused
            && matches!(
                j.trigger,
                Some(crate::tools::cron::CronTrigger::Location { .. })
            )
    });
    json!({
        "ok": true,
        "enabled": state.storage.user_location_auto_enabled(),
        "auto": state.storage.user_location_auto(),
        "location_watch_active": location_watch_active,
    })
}

/// `GET /api/settings/user-location-auto` → 200
/// `{ok: true, enabled: bool, auto: <record> | null,
/// location_watch_active: bool}`. The
/// AUTO-detected location record (kv `settings.user_location_auto`)
/// plus the detection on/off flag (absent flag = enabled).
pub async fn get_user_location_auto(State(state): State<AppState>) -> Json<Value> {
    Json(user_location_auto_payload(&state))
}

/// `PUT /api/settings/user-location-auto` — accepts EITHER
/// `{enabled: bool}` (toggle auto-detection) OR
/// `{report: {source, label?, lat?, lon?, accuracy_m?, accuracy_label?}}`
/// (a detection report, e.g. from the desktop shell's OS location).
/// The report is validated (source must be one of the three
/// provenance values; coordinates must come as a plausible pair),
/// stamped with `detected_at = now`, and stored; when coordinates
/// arrive without a label, the label is reverse-geocoded server-side.
/// A report is only storable when the resulting record has a
/// non-empty display anchor — a label OR a coordinate pair (after
/// the reverse-geocode fill): a record with neither would surface
/// in `get_current_location` as `found:true` with an empty location
/// string, so it is rejected with 400 and any existing good record
/// is left untouched. The stored `accuracy_label` is always derived
/// server-side from source + accuracy; a caller-supplied label is
/// ignored. Responds with the GET shape. 400 on a malformed body.
pub async fn set_user_location_auto(
    State(state): State<AppState>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    if let Some(report) = body.get("report") {
        let record = parse_auto_location_report(report).await?;
        state
            .storage
            .set_user_location_auto(Some(&record))
            .map_err(storage_error)?;
        return Ok(Json(user_location_auto_payload(&state)));
    }
    if let Some(enabled) = body.get("enabled") {
        let enabled = match enabled {
            Value::Bool(b) => *b,
            _ => return Err(ApiError::bad_request("enabled must be a boolean")),
        };
        state
            .storage
            .set_user_location_auto_enabled(enabled)
            .map_err(storage_error)?;
        return Ok(Json(user_location_auto_payload(&state)));
    }
    Err(ApiError::bad_request(
        "body must carry `enabled` (bool) or `report` (object)",
    ))
}

/// `DELETE /api/settings/user-location-auto` → 200 with the GET
/// shape (`auto: null`). Clears ONLY the stored auto-detected
/// record — the same clear-by-removal convention as the manual
/// location's empty-string PUT: the value goes back to "never
/// detected". The detection on/off flag and the user-stated
/// location are untouched, and re-detection can store a fresh
/// record at any time. Idempotent: deleting with no record stored
/// is a 200 no-op. Afterwards the `get_current_location` cascade
/// finds no stored auto record (it reads this same kv key).
pub async fn delete_user_location_auto(
    State(state): State<AppState>,
) -> Result<Json<Value>, ApiError> {
    state
        .storage
        .set_user_location_auto(None)
        .map_err(storage_error)?;
    Ok(Json(user_location_auto_payload(&state)))
}

/// Validate a `{report: ...}` body into a storable record. Fills the
/// label via server-side reverse geocoding when coordinates arrive
/// without one, and stamps `detected_at`.
async fn parse_auto_location_report(
    report: &Value,
) -> Result<crate::storage::UserLocationAuto, ApiError> {
    let bad = |msg: &str| ApiError::bad_request(msg.to_string());
    let report = report
        .as_object()
        .ok_or_else(|| bad("report must be an object"))?;
    let source = match report.get("source") {
        Some(Value::String(s)) if crate::storage::USER_LOCATION_AUTO_SOURCES.contains(&s.as_str()) => {
            s.clone()
        }
        _ => {
            return Err(bad(
                "report.source must be one of: auto-os, auto-browser, auto-ip",
            ))
        }
    };
    let opt_string = |key: &str| -> Result<Option<String>, ApiError> {
        match report.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) => Ok(Some(s.trim().to_string()).filter(|v| !v.is_empty())),
            _ => Err(bad(&format!("report.{key} must be a string"))),
        }
    };
    let opt_number = |key: &str| -> Result<Option<f64>, ApiError> {
        match report.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Number(n)) => match n.as_f64().filter(|v| v.is_finite()) {
                Some(v) => Ok(Some(v)),
                None => Err(bad(&format!("report.{key} must be a finite number"))),
            },
            _ => Err(bad(&format!("report.{key} must be a number"))),
        }
    };
    let mut label = opt_string("label")?;
    let lat = opt_number("lat")?;
    let lon = opt_number("lon")?;
    if lat.is_some() != lon.is_some() {
        return Err(bad("report.lat and report.lon must be given together"));
    }
    if let (Some(lat), Some(lon)) = (lat, lon) {
        if !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lon) {
            return Err(bad("report.lat/report.lon are out of range"));
        }
        if label.is_none() {
            label = crate::tools::geolocate::reverse_geocode(lat, lon).await;
        }
    }
    let accuracy_m = opt_number("accuracy_m")?;
    if let Some(m) = accuracy_m {
        if m < 0.0 {
            return Err(bad("report.accuracy_m must not be negative"));
        }
    }
    // D2: the honesty label is SERVER-owned. Any caller-supplied
    // `accuracy_label` is disregarded (not even read): the stored
    // label is derived from the verified source + accuracy, with
    // the exact wording the `get_current_location` cascade uses —
    // a coarse IP fix can never be dressed up as an "exact street
    // address" by the reporting client.
    let accuracy_label = crate::tools::geolocate::derive_accuracy_label(&source, accuracy_m);
    let record = crate::storage::UserLocationAuto {
        label,
        lat,
        lon,
        source,
        accuracy_m,
        accuracy_label,
        detected_at: crate::server::state::now_epoch(),
    };
    // D1 validity rule: the record must carry a displayable anchor —
    // a non-blank label or a coordinate pair (the two things
    // `display_label()` can render). A source-only report has
    // neither: storing it would make `get_current_location` report
    // `found:true` with an empty location. Reject it; the caller of
    // this route leaves any previously stored record untouched on
    // error.
    if record.display_label().is_empty() {
        return Err(bad(
            "report must carry a label or coordinates — an auto-location record needs a displayable anchor",
        ));
    }
    Ok(record)
}


#[cfg(test)]
#[path = "bot_groups_tests.rs"]
mod tests;
