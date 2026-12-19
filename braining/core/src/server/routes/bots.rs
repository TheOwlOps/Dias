//! Custom-bot routes: `GET/POST /api/bots`,
//! `POST /api/bots/active`, `GET/PUT/DELETE /api/bots/{id}`,
//! `POST /api/bots/{id}/message` (one real harness turn as the bot).

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};

use super::super::{
    normalize_str_list,
    state::{
        normalize_avatar_color, normalize_avatar_variant, AppState, Bot, NewBot,
        ProviderOverride, TurnRequest,
    },
    ApiError, JsonBody, StorageError,
};
use super::chat::{friendly_turn_error, resolve_bot_context, NOT_CONFIGURED_MESSAGE, PERSONALITY_RULE};
use crate::groups::{primary_system_block, roster_line, sanitize_group_text};
use crate::harness::types::MessageImage;
use crate::server::TurnError;

fn storage_error(e: StorageError, fallback_500: &str) -> ApiError {
    match e {
        StorageError::NotFound(msg) => ApiError::not_found(msg),
        StorageError::Invalid(msg) => ApiError::bad_request(msg),
        StorageError::Internal(_) => ApiError::new(
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            fallback_500,
        ),
    }
}

/// Serialize a bot for an API response, joining the roster-level
/// Primary Bot designation (Primary Bot design §3.1/Q2: `is_primary`
/// is a route join over the `roster.primary_bot_id` key, never a
/// field on the stored `Bot` struct — the designation is roster
/// state, not bot state).
fn bot_response_json(bot: &Bot, primary_id: Option<&str>) -> Value {
    let mut v = serde_json::to_value(bot).unwrap_or(Value::Null);
    if let Value::Object(map) = &mut v {
        map.insert(
            "is_primary".to_string(),
            json!(primary_id == Some(bot.id.as_str())),
        );
    }
    v
}

/// Live working status of one bot, derived ONLY from the turn state
/// the server itself holds — never from anything a model reported.
/// `working` when a 1:1 turn is running for this bot: either under its
/// `bot:` key (`POST /api/bots/{id}/message`, cron) or under any of its
/// scoped chat sessions (`chat:botchat_<bot_id>_…`, `POST /api/chat`).
/// Both turn stores count: the legacy [`TurnLocks`] and the
/// [`TurnPool`] the chat / bot-message / group routes run in now
/// (parallel-chat) — a turn in either store means working, same as
/// the turn-status route. Group turns key on the group, not the bot,
/// so they are not attributed here. Shape: `{state: "working"|"idle",
/// via}`.
fn bot_live_status(state: &AppState, bot_id: &str) -> Value {
    use super::super::state::{bot_turn_key, chat_turn_key};
    let bot_key = bot_turn_key(bot_id);
    if state.turn.is_running(&bot_key) || state.pool.has_active(&bot_key) {
        return json!({ "state": "working", "via": "bot" });
    }
    let chat_prefix = chat_turn_key(&format!("botchat_{bot_id}_"));
    if state.turn.any_running_prefix(&chat_prefix) || state.pool.has_active_prefix(&chat_prefix) {
        return json!({ "state": "working", "via": "chat" });
    }
    json!({ "state": "idle", "via": Value::Null })
}

/// [`bot_response_json`] plus the bot's live [`bot_live_status`].
fn bot_response_json_live(state: &AppState, bot: &Bot, primary_id: Option<&str>) -> Value {
    let mut v = bot_response_json(bot, primary_id);
    if let Value::Object(map) = &mut v {
        map.insert("status".to_string(), bot_live_status(state, &bot.id));
    }
    v
}

/// `GET /api/bots` → `{bots, count}` (active bot first).
pub async fn list_bots(State(state): State<AppState>) -> Json<Value> {
    let bots = state.storage.list_bots();
    let primary_id = state.storage.primary_bot_id();
    let bots: Vec<Value> = bots
        .iter()
        .map(|b| bot_response_json_live(&state, b, primary_id.as_deref()))
        .collect();
    let count = bots.len();
    Json(json!({ "bots": bots, "count": count }))
}

fn opt_string(body: &serde_json::Map<String, Value>, key: &str) -> Result<String, ApiError> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(String::new()),
        Some(Value::String(s)) => Ok(s.clone()),
        Some(_) => Err(ApiError::bad_request(format!("{key} must be a string"))),
    }
}

fn opt_str_list(
    body: &serde_json::Map<String, Value>,
    key: &str,
) -> Result<Option<Vec<String>>, ApiError> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => normalize_str_list(v, key)
            .map(Some)
            .map_err(ApiError::bad_request),
    }
}

/// `POST /api/bots` → 201 `{ok: true, bot}`.
/// `name` missing/blank → 400 `"name is required"`.
pub async fn create_bot(
    State(state): State<AppState>,
    JsonBody(body): JsonBody,
) -> Result<(axum::http::StatusCode, Json<Value>), ApiError> {
    let name = match body.get("name").and_then(|v| v.as_str()) {
        Some(n) if !n.trim().is_empty() => n.trim().to_string(),
        _ => return Err(ApiError::bad_request("name is required")),
    };
    let avatar_variant = match body.get("avatar_variant") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            normalize_avatar_variant(Some(s)).map_err(ApiError::bad_request)?
        }
        Some(_) => return Err(ApiError::bad_request("avatar_variant must be a string")),
    };
    let avatar_color = match body.get("avatar_color") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            normalize_avatar_color(Some(s)).map_err(ApiError::bad_request)?
        }
        Some(_) => return Err(ApiError::bad_request("avatar_color must be a string")),
    };
    let input = NewBot {
        name,
        description: opt_string(&body, "description")?,
        system_prompt: opt_string(&body, "system_prompt")?,
        avatar_emoji: {
            let e = opt_string(&body, "avatar_emoji")?;
            if e.is_empty() { "🤖".to_string() } else { e }
        },
        avatar_variant,
        avatar_color,
        allowed_tools: opt_str_list(&body, "allowed_tools")?,
        denied_tools: opt_str_list(&body, "denied_tools")?,
        channel_bindings: opt_str_list(&body, "channel_bindings")?,
        skill_names: opt_str_list(&body, "skill_names")?.unwrap_or_default(),
        provider_id: opt_string(&body, "provider_id").ok().filter(|v| !v.trim().is_empty()),
        model: opt_string(&body, "model").ok().filter(|v| !v.trim().is_empty()),
        // Direct creation is never template-minted.
        template_key: None,
    };
    match state.storage.create_bot(input) {
        Ok(bot) => {
            // New bots are born Super: the record already carries
            // the flag and the Initiative override (storage sets
            // them); apply the rest of the package (Goal Runner +
            // agent dispatch grants). Best-effort — a package
            // failure must not fail the creation; the owner can
            // re-apply the whole package from the panel toggle.
            let bot = match super::super::super_agent::set_super_agent(&state, &bot.id, true) {
                Ok((bot, _view)) => bot,
                Err(e) => {
                    eprintln!(
                        "[dias-core] super-agent apply for new bot '{}' failed: {e:?}",
                        bot.id
                    );
                    bot
                }
            };
            Ok((
                axum::http::StatusCode::CREATED,
                Json(json!({ "ok": true, "bot": bot })),
            ))
        }
        Err(e) => Err(storage_error(e, "failed to create bot")),
    }
}

/// `GET /api/bots/{id}` → 200 `{ok: true, bot}`; missing → 404.
/// (Previously this route was PUT/DELETE-only; GET returned 405.)
pub async fn get_bot(
    State(state): State<AppState>,
    Path(bot_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if bot_id.is_empty() || bot_id == "active" {
        // "/api/bots/active" is POST-only — never a bot id.
        return Err(ApiError::not_found("not found"));
    }
    match state.storage.get_bot(&bot_id) {
        Some(bot) => {
            let primary_id = state.storage.primary_bot_id();
            Ok(Json(json!({
                "ok": true,
                "bot": bot_response_json_live(&state, &bot, primary_id.as_deref()),
            })))
        }
        None => Err(ApiError::not_found(format!("bot not found: '{bot_id}'"))),
    }
}

/// `PUT /api/bots/{id}/primary` → 200 `{ok: true, bot}`.
///
/// Designate this bot as the roster's Primary Bot (Primary Bot
/// design §3.1), replacing any previous designation — there is at
/// most one primary at a time. Owner-only: no bot tool can reach
/// this (mirrors `initiative_enabled` / `sender_allowlist`).
/// Unknown bot → 404.
pub async fn set_bot_primary(
    State(state): State<AppState>,
    Path(bot_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if bot_id.is_empty() || bot_id == "active" {
        return Err(ApiError::not_found("not found"));
    }
    let bot = state
        .storage
        .get_bot(&bot_id)
        .ok_or_else(|| ApiError::not_found(format!("bot not found: '{bot_id}'")))?;
    state
        .storage
        .set_primary_bot_id(Some(&bot_id))
        .map_err(|e| storage_error(e, "failed to designate primary bot"))?;
    Ok(Json(json!({
        "ok": true,
        "bot": bot_response_json(&bot, Some(bot_id.as_str())),
    })))
}

/// `DELETE /api/bots/{id}/primary` → 200 `{ok: true, bot}`.
///
/// Clear the Primary Bot designation when this bot holds it;
/// a no-op (still 200) when another bot is primary or none is.
/// Unknown bot → 404.
pub async fn unset_bot_primary(
    State(state): State<AppState>,
    Path(bot_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if bot_id.is_empty() || bot_id == "active" {
        return Err(ApiError::not_found("not found"));
    }
    let bot = state
        .storage
        .get_bot(&bot_id)
        .ok_or_else(|| ApiError::not_found(format!("bot not found: '{bot_id}'")))?;
    if state.storage.primary_bot_id().as_deref() == Some(bot_id.as_str()) {
        state
            .storage
            .set_primary_bot_id(None)
            .map_err(|e| storage_error(e, "failed to clear primary bot"))?;
    }
    Ok(Json(json!({
        "ok": true,
        "bot": bot_response_json(&bot, None),
    })))
}

/// `PUT /api/bots/{id}/super-agent` → 200 `{ok: true, bot, super_agent}`.
///
/// Apply (`{"enabled": true}`) or remove (`{"enabled": false}`) the
/// bot's Super Agent package in one call: Goal Runner on/off
/// (budgets and quiet hours kept), the Initiative override, and
/// external-agent dispatch grants (every registered agent when
/// turning on, none when turning off). Owner-only: no bot tool can
/// reach this. Missing/non-bool `enabled` → 400; unknown bot → 404.
pub async fn set_bot_super_agent(
    State(state): State<AppState>,
    Path(bot_id): Path<String>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    if bot_id.is_empty() || bot_id == "active" {
        return Err(ApiError::not_found("not found"));
    }
    let enabled = body
        .get("enabled")
        .and_then(Value::as_bool)
        .ok_or_else(|| ApiError::bad_request("enabled (bool) is required"))?;
    let (bot, view) = super::super::super_agent::set_super_agent(&state, &bot_id, enabled)
        .map_err(|e| storage_error(e, "failed to set super agent"))?;
    let primary_id = state.storage.primary_bot_id();
    Ok(Json(json!({
        "ok": true,
        "bot": bot_response_json(&bot, primary_id.as_deref()),
        "super_agent": view,
    })))
}

/// Roster cap for the Primary Bot's prompt block (design §3.2/Q27):
/// the DM executor resolves names against the whole roster, so bots
/// past the cap stay reachable by name even though they are not
/// listed in the block.
pub(crate) const PRIMARY_ROSTER_CAP: usize = 20;

/// Build the Primary Bot coordination block for a 1:1 turn of
/// `bot_id`, or `None` when that bot is not the currently designated
/// primary (design §3.2/Q3: assembled at the route layer from fresh
/// storage reads, so a designation change or a `description` edit
/// applies on the very next turn). The roster is read fresh from
/// `list_bots()` — the merged bot type that carries `description` —
/// one [`roster_line`] per teammate, capped at
/// [`PRIMARY_ROSTER_CAP`] with an overflow line; a name shared by
/// two or more bots is marked on its line, because DM routing
/// resolves by first name match (§3.2/Q29).
pub(crate) fn primary_block_for_turn(state: &AppState, bot_id: &str) -> Option<String> {
    if state.storage.primary_bot_id().as_deref() != Some(bot_id) {
        return None;
    }
    let overlay = crate::groups::primary_map::overlay(bot_id);
    primary_block_with_overlay(state, bot_id, &overlay)
}

/// [`primary_block_for_turn`] with the role-map overlay supplied by
/// the caller (design §3.4): each teammate's roster line carries
/// the primary's OWN learned record for that teammate — tallied DM
/// outcomes plus its `primary_note` note — rendered by
/// [`crate::groups::primary_map::overlay_line_suffix`]. The overlay
/// is keyed by the PRIMARY's id and read only for the primary's own
/// block; an entry for a bot no longer on the roster never renders
/// (the render iterates the live roster), and another bot's overlay
/// is never consulted here.
pub(crate) fn primary_block_with_overlay(
    state: &AppState,
    bot_id: &str,
    overlay: &crate::groups::primary_map::PrimaryOverlay,
) -> Option<String> {
    let primary_id = state.storage.primary_bot_id()?;
    if primary_id != bot_id {
        return None;
    }
    let me = state.storage.get_bot(bot_id)?;
    let bots = state.storage.list_bots();
    let mut name_counts: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for b in &bots {
        *name_counts.entry(b.name.as_str()).or_default() += 1;
    }
    let teammates: Vec<&Bot> = bots.iter().filter(|b| b.id != bot_id).collect();
    let mut lines: Vec<String> = teammates
        .iter()
        .take(PRIMARY_ROSTER_CAP)
        .map(|b| {
            let mut line = roster_line(&b.id, &b.name, &b.description, false);
            if name_counts.get(b.name.as_str()).copied().unwrap_or(0) > 1 {
                line.push_str(" [duplicate name — dm_bot resolves the first match]");
            }
            if let Some(stats) = overlay.teammates.get(&b.id) {
                if let Some(suffix) =
                    crate::groups::primary_map::overlay_line_suffix(stats)
                {
                    line.push_str(&suffix);
                }
            }
            line
        })
        .collect();
    if teammates.len() > PRIMARY_ROSTER_CAP {
        lines.push(format!(
            "- …and {} more bots — still reachable by name via `dm_bot`.",
            teammates.len() - PRIMARY_ROSTER_CAP
        ));
    }
    Some(primary_system_block(&me.name, &lines.join("\n")))
}

/// Append the primary block to a composed system prompt (route
/// layer, AFTER `compose_system_prompt` — the prompt-cache section
/// order is untouched, design §3.2/Q4). A missing base prompt
/// degrades to the block alone.
pub(crate) fn with_primary_block(system_prompt: Option<String>, block: &str) -> Option<String> {
    Some(match system_prompt {
        Some(mut p) => {
            p.push_str("\n\n");
            p.push_str(block);
            p
        }
        None => block.to_string(),
    })
}

/// End-of-turn role-map tally (design §3.4/§10.1-Q10): fold every
/// DM row `bot_id` sent — global rows plus the rows of the groups
/// it belongs to — into its primary overlay by DM-id watermark.
/// Called at the end of the primary's owner 1:1 turns on both 1:1
/// paths (`POST /api/chat` and the bot-message dispatch); a no-op
/// for any bot that is not the currently designated primary, so
/// both routes can call it unconditionally for their turn's bot.
/// Best-effort by design: a tally failure is logged, never allowed
/// to fail the turn it trails.
pub(crate) fn tally_primary_overlay(storage: &dyn super::super::state::Storage, bot_id: &str) {
    tally_primary_overlay_at(
        storage,
        bot_id,
        &crate::groups::primary_map::primary_map_path(),
    )
}

/// Every DM row `bot_id` SENT — the global list plus the rows of
/// each group it belongs to. The one gather shared by the two
/// primary consumers that read across both lists: the role-map
/// tally below and the Initiative route's primary signals (P3).
pub(crate) fn primary_sent_dm_rows(
    storage: &dyn super::super::state::Storage,
    bot_id: &str,
) -> Vec<crate::groups::dm::BotDM> {
    let mut dms = storage.list_global_dms();
    for group in storage.list_bot_groups() {
        if group.bot_ids.iter().any(|id| id == bot_id) {
            dms.extend(storage.list_bot_dms(&group.id));
        }
    }
    dms
}

/// [`tally_primary_overlay`] with the store path supplied (tests).
pub(crate) fn tally_primary_overlay_at(
    storage: &dyn super::super::state::Storage,
    bot_id: &str,
    path: &std::path::Path,
) {
    if storage.primary_bot_id().as_deref() != Some(bot_id) {
        return;
    }
    let dms = primary_sent_dm_rows(storage, bot_id);
    if dms.is_empty() {
        return;
    }
    if let Err(e) = crate::groups::primary_map::tally_dms_at(
        path,
        bot_id,
        &dms,
        super::super::state::now_epoch(),
    ) {
        eprintln!("[dias-core] primary role-map tally failed for {bot_id}: {e}");
    }
}

/// `PUT /api/bots/{id}` — partial update → 200 `{ok: true, bot}`.
/// Unknown fields are ignored; missing bot → 404.
/// GET /api/bots/{id}/memory — the bot's long-term memory facts,
/// so the user can see what the bot remembers about them.
pub async fn get_bot_memory(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if state.storage.get_bot(&id).is_none() {
        return Err(ApiError::not_found(format!("unknown bot: {id}")));
    }
    let facts: Vec<Value> = crate::tools::memory::facts_for(&id)
        .iter()
        .map(|f| serde_json::json!({ "id": f.id, "text": f.text, "created_at": f.created_at }))
        .collect();
    Ok(Json(serde_json::json!({
        "bot_id": id,
        "count": facts.len(),
        "facts": facts,
    })))
}

/// GET /api/bots/{id}/lessons — the bot's learned lessons (all
/// statuses) plus its learning on/off state, for the Learnings
/// queue. Drafts are the machine-generated lessons waiting for the
/// owner's decision; only ACTIVE lessons are ever injected.
pub async fn get_bot_lessons(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if state.storage.get_bot(&id).is_none() {
        return Err(ApiError::not_found(format!("unknown bot: {id}")));
    }
    let lessons: Vec<Value> = crate::tools::lessons::list_lessons(&id)
        .iter()
        .map(crate::tools::lessons::lesson_json)
        .collect();
    Ok(Json(serde_json::json!({
        "bot_id": id,
        "count": lessons.len(),
        "learning_enabled": crate::tools::lessons::learning_enabled(&id),
        "lessons": lessons,
    })))
}

fn lesson_store_error(e: crate::tools::ToolError) -> ApiError {
    ApiError::new(
        axum::http::StatusCode::INTERNAL_SERVER_ERROR,
        e.to_string(),
    )
}

/// POST /api/bots/{id}/lessons/{lesson_id}/approve — a draft lesson
/// becomes active (injectable). Approving an already-active lesson
/// is a no-op success; an unknown id is a 404.
pub async fn approve_bot_lesson(
    State(state): State<AppState>,
    Path((id, lesson_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    if state.storage.get_bot(&id).is_none() {
        return Err(ApiError::not_found(format!("unknown bot: {id}")));
    }
    match crate::tools::lessons::approve_lesson(&id, &lesson_id) {
        Ok(Some(lesson)) => Ok(Json(serde_json::json!({
            "ok": true,
            "lesson": crate::tools::lessons::lesson_json(&lesson),
        }))),
        Ok(None) => Err(ApiError::not_found(format!("unknown lesson: {lesson_id}"))),
        Err(e) => Err(lesson_store_error(e)),
    }
}

/// POST /api/bots/{id}/lessons/{lesson_id}/reject — the owner's
/// "no" for a drafted lesson: it is deleted and can never become
/// injectable. (DELETE on the same path is the general delete.)
pub async fn reject_bot_lesson(
    State(state): State<AppState>,
    Path((id, lesson_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    delete_bot_lesson(State(state), Path((id, lesson_id))).await
}

/// DELETE /api/bots/{id}/lessons/{lesson_id} — remove one lesson.
pub async fn delete_bot_lesson(
    State(state): State<AppState>,
    Path((id, lesson_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    if state.storage.get_bot(&id).is_none() {
        return Err(ApiError::not_found(format!("unknown bot: {id}")));
    }
    match crate::tools::lessons::delete_lesson(&id, &lesson_id) {
        Ok(true) => Ok(Json(serde_json::json!({ "ok": true, "removed": true }))),
        Ok(false) => Err(ApiError::not_found(format!("unknown lesson: {lesson_id}"))),
        Err(e) => Err(lesson_store_error(e)),
    }
}

/// POST /api/bots/{id}/learning — body `{enabled: bool}`: the
/// per-bot learning switch. Off stops injection AND machine
/// drafting; stored lessons are kept.
pub async fn set_bot_learning(
    State(state): State<AppState>,
    Path(id): Path<String>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    if state.storage.get_bot(&id).is_none() {
        return Err(ApiError::not_found(format!("unknown bot: {id}")));
    }
    let enabled = body
        .get("enabled")
        .and_then(Value::as_bool)
        .ok_or_else(|| ApiError::bad_request("enabled (bool) is required"))?;
    crate::tools::lessons::set_learning_enabled(&id, enabled).map_err(lesson_store_error)?;
    Ok(Json(serde_json::json!({
        "ok": true,
        "bot_id": id,
        "learning_enabled": enabled,
    })))
}

/// DELETE /api/bots/{id}/memory/{fact_id} — forget one fact.
pub async fn delete_bot_memory_fact(
    State(state): State<AppState>,
    Path((id, fact_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    if state.storage.get_bot(&id).is_none() {
        return Err(ApiError::not_found(format!("unknown bot: {id}")));
    }
    match crate::tools::memory::remove_fact(&id, &fact_id) {
        Ok(true) => Ok(Json(serde_json::json!({ "ok": true, "removed": true }))),
        Ok(false) => Err(ApiError::not_found(format!("unknown fact: {fact_id}"))),
        Err(e) => Err(ApiError::new(
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            e.to_string(),
        )),
    }
}

pub async fn update_bot(
    State(state): State<AppState>,
    Path(bot_id): Path<String>,
    JsonBody(mut body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    if bot_id.is_empty() || bot_id == "active" {
        // "/api/bots/active" is POST-only — never a bot id.
        return Err(ApiError::not_found("not found"));
    }
    // A bool `super_agent` in a generic PATCH means "apply/remove
    // the whole Super package", not just the flag: split it out,
    // let the rest of the patch go through storage as usual, then
    // apply the package and answer with its bot. A null
    // `super_agent` keeps plain storage semantics (back to
    // legacy/undecided) and is NOT intercepted.
    let super_flag = match body.get("super_agent") {
        Some(Value::Bool(b)) => Some(*b),
        _ => None,
    };
    if let Some(enabled) = super_flag {
        body.remove("super_agent");
        if !body.is_empty() {
            state
                .storage
                .update_bot(&bot_id, &body)
                .map_err(|e| storage_error(e, "failed to update bot"))?;
        }
        let (bot, _view) = super::super::super_agent::set_super_agent(&state, &bot_id, enabled)
            .map_err(|e| storage_error(e, "failed to update bot"))?;
        return Ok(Json(json!({ "ok": true, "bot": bot })));
    }
    match state.storage.update_bot(&bot_id, &body) {
        Ok(bot) => Ok(Json(json!({ "ok": true, "bot": bot }))),
        Err(e) => Err(storage_error(e, "failed to update bot")),
    }
}

/// `DELETE /api/bots/{id}` → 200 `{ok: true}`; missing → 404.
pub async fn delete_bot(
    State(state): State<AppState>,
    Path(bot_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if bot_id.is_empty() || bot_id == "active" {
        return Err(ApiError::not_found("not found"));
    }
    if !state.storage.delete_bot(&bot_id) {
        return Err(ApiError::not_found(format!("bot not found: '{bot_id}'")));
    }
    // Release any decisions this bot was parked on: resolve them to
    // Deny so the parked turns end NOW instead of hanging until the
    // broker timeout (their DM — the only surface that could decide
    // them under their own bot id — is gone). The desktop also
    // renders such orphans in any open DM, so this is belt-and-braces
    // for the common case, not the only path.
    let denied = crate::server::approvals::deny_bot_pendings(&bot_id);
    if denied > 0 {
        eprintln!(
            "[dias-core] deleted bot '{bot_id}': denied {denied} parked approval pending(s)"
        );
    }
    // The bot's computer dies with it: purge its browser profile so
    // saved logins neither linger on disk nor can be resurrected by a
    // later call naming this id. Best-effort — a purge failure must
    // NOT fail the delete (the bot row is already gone). If the
    // sidecar RPC itself fails (e.g. the sidecar cannot start), fall
    // back to deleting the profile dir from core, using the Rust
    // mirror of the sidecar's botDir/profileDir rules. Only the
    // `browser/` profile is removed; other files under bots/<id>/
    // (memory, downloads) belong to other subsystems.
    if let Err(e) = crate::tools::browser::manager().purge_bot(&bot_id).await {
        eprintln!(
            "[dias-core] browser purge for deleted bot '{bot_id}' failed via sidecar ({e}); \
             falling back to direct profile-dir removal"
        );
        match crate::tools::browser::purge_bot_profile_dir(&bot_id) {
            Ok(_) => {}
            Err(e2) => eprintln!(
                "[dias-core] browser profile purge fallback for bot '{bot_id}' also failed: {e2}"
            ),
        }
    }
    // The bot's routines die with it: remove its cron jobs and
    // staged routine drafts, and drop each removed job's trigger
    // state. Without this the jobs would keep firing into a missing
    // bot (each fire a wasted turn slot and a failure record) until
    // the consecutive-failure guardrail disabled them, and the
    // records would linger in crons.json forever. Best-effort like
    // the purges above — the bot row is already gone.
    let (removed_job_ids, drafts_removed) = purge_bot_routine_state(
        &crate::server::state::dias_home_dir(),
        &bot_id,
    );
    for job_id in &removed_job_ids {
        crate::server::routine_triggers::forget_job_state(job_id);
    }
    if !removed_job_ids.is_empty() || drafts_removed > 0 {
        eprintln!(
            "[dias-core] deleted bot '{bot_id}': removed {} cron job(s) and \
             {drafts_removed} routine draft(s)",
            removed_job_ids.len()
        );
    }
    // The bot's Deal Watcher watches die with it too (same purge
    // discipline as its routines): without this they would keep
    // being fetched for a bot that no longer exists and their
    // alerts would linger in the store forever. Best-effort.
    match crate::tools::price_watch::remove_watches_for_bot_at(
        &crate::server::state::dias_home_dir(),
        &bot_id,
    ) {
        Ok(n) if n > 0 => {
            eprintln!("[dias-core] deleted bot '{bot_id}': removed {n} price watch(es)")
        }
        Ok(_) => {}
        Err(e) => {
            eprintln!("[dias-core] price watch cleanup for deleted bot '{bot_id}' failed: {e}")
        }
    }
    // The bot's shift reports die with it too (same purge
    // discipline): summaries of a deleted bot's autonomous runs
    // have no owner surface left to be read from. Best-effort.
    let reports_removed = crate::server::shift_reports::remove_for_bot_at(
        &crate::server::state::dias_home_dir(),
        &bot_id,
    );
    if reports_removed > 0 {
        eprintln!(
            "[dias-core] deleted bot '{bot_id}': removed {reports_removed} shift report(s)"
        );
    }
    Ok(Json(json!({ "ok": true })))
}

/// Remove a deleted bot's cron jobs and staged routine drafts
/// from `home`. Returns the removed job ids (so the caller can
/// drop each job's trigger state) and the number of drafts
/// removed. File errors are logged and swallowed: bot deletion
/// must not fail on routine cleanup.
fn purge_bot_routine_state(
    home: &std::path::Path,
    bot_id: &str,
) -> (Vec<String>, usize) {
    let removed_job_ids =
        match crate::tools::cron::remove_jobs_for_bot_at(home, bot_id) {
            Ok(ids) => ids,
            Err(e) => {
                eprintln!(
                    "[dias-core] cron cleanup for deleted bot '{bot_id}' failed: {e}"
                );
                Vec::new()
            }
        };
    let drafts_removed =
        match crate::server::routine_drafts::remove_drafts_for_bot_at(home, bot_id) {
            Ok(n) => n,
            Err(e) => {
                eprintln!(
                    "[dias-core] routine draft cleanup for deleted bot '{bot_id}' failed: {e}"
                );
                0
            }
        };
    (removed_job_ids, drafts_removed)
}

/// `PUT`/`DELETE /api/bots/active` → 404: it is a POST-only action,
/// never a bot id (mirrors Python's explicit exclusion).
pub async fn active_not_a_bot_id() -> ApiError {
    ApiError::not_found("not found")
}

/// `POST /api/bots/active` — body `{bot_id}` → 200 `{ok: true, bot}`.
///
/// Marks the bot active (available). Every bot is online by default; this
/// never deactivates other bots. Kept for API compatibility — bot selection
/// is client-side.
pub async fn set_active(
    State(state): State<AppState>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    let bot_id = match body.get("bot_id").and_then(|v| v.as_str()) {
        Some(id) if !id.trim().is_empty() => id.trim().to_string(),
        _ => return Err(ApiError::bad_request("bot_id is required")),
    };
    if !state.storage.set_active_bot(&bot_id) {
        return Err(ApiError::not_found(format!("bot not found: '{bot_id}'")));
    }
    // Return the bot that was just activated, not an arbitrary active one.
    let bot = state.storage.get_bot(&bot_id);
    Ok(Json(json!({ "ok": true, "bot": bot })))
}

/// `POST /api/bots/{id}/message` — body `{text, from_name?,
/// session_id?, images?}` → 200 `{ok: true, bot_id, reply}`.
///
/// One real harness turn as this bot (its own system prompt + tool
/// allowlist, session `botmsg_<bot_id>`). `images` ride the same
/// validation and body shape as the group route (`[{mime,
/// data_base64}]`); a message may carry images with no text at all.
/// Blank `text` (without images) → 400, unknown bot → 404, no LLM
/// provider → 503, turn queue full → 429, failed turn → 500.
/// Replies are never faked.
pub async fn message_bot(
    State(state): State<AppState>,
    Path(bot_id): Path<String>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    if bot_id.is_empty() || bot_id == "active" {
        // "/api/bots/active" is POST-only — never a bot id.
        return Err(ApiError::not_found("not found"));
    }
    // Attachments for this message (validated exactly like the
    // chat and group routes): images are vision input; videos are
    // not — validation has already stored them under
    // `$DIAS_HOME/uploads/`, and their reference lines are appended
    // to the text below so the bot can analyse them with
    // `video_analyze`.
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
    let bot = state
        .storage
        .get_bot(&bot_id)
        .ok_or_else(|| ApiError::not_found(format!("unknown bot_id: '{bot_id}'")))?;
    let from_name = match body.get("from_name") {
        None | Some(Value::Null) => "user".to_string(),
        Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_string(),
        Some(Value::String(_)) => "user".to_string(),
        Some(_) => return Err(ApiError::bad_request("from_name must be a string")),
    };

    // Session isolation: the client may request a session variant (for /new
    // and /resume), but it MUST be namespaced under this bot — otherwise a
    // crafted request could read/write another bot's history.
    let default_session = format!("botmsg_{bot_id}");
    let session_id = match body.get("session_id").and_then(|v| v.as_str()) {
        Some(sid) => {
            let sid = sid.trim();
            if sid == default_session || sid.starts_with(&format!("{default_session}_")) {
                sid.to_string()
            } else {
                return Err(ApiError::bad_request("session_id must belong to this bot"));
            }
        }
        None => default_session.clone(),
    };
    // Routing is automatic — a client-sent "mode" is ignored.
    let mode: Option<String> = None;
    let reply = run_bot_message_turn(&state, &bot, &text, &from_name, &session_id, mode, images)
        .await
        .map_err(|e| match e {
            BotTurnError::NotConfigured => ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                NOT_CONFIGURED_MESSAGE,
            ),
            BotTurnError::Busy => {
                ApiError::new(StatusCode::TOO_MANY_REQUESTS, "turn queue full")
            }
            BotTurnError::Failed(msg) => {
                state.api_log(format!("bot chat turn failed: {msg}"));
                ApiError::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    friendly_turn_error(&msg),
                )
            }
            BotTurnError::FailedWithLlm { msg, err } => {
                state.api_log(format!("bot chat turn failed: {msg}"));
                ApiError::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    super::chat::friendly_llm_turn_error(&msg, &err),
                )
            }
        })?;
    Ok(Json(json!({ "ok": true, "bot_id": bot.id, "reply": reply })))
}

/// Why a programmatic bot turn did not run. The HTTP route maps these
/// to status codes; the cron scheduler logs and skips.
#[derive(Debug)]
pub(crate) enum BotTurnError {
    /// No LLM provider configured (route: 503).
    NotConfigured,
    /// The TurnPool refused intake: this bot's turn queue is full
    /// (>10 turns already waiting — parallel-chat §2.1). Turns are
    /// no longer refused for merely running concurrently: they
    /// queue under the shared per-bot budget instead. (route: 429;
    /// cron/goal/long-run callers keep their retry-via-ticket
    /// handling for this case.)
    Busy,
    /// The harness turn itself failed (route: 500).
    Failed(String),
    /// The turn failed with a structured provider error (route: 500,
    /// rendered via the structured friendly message).
    FailedWithLlm {
        msg: String,
        err: crate::harness::types::LlmError,
    },
}

/// The full outcome of one bot-message turn: the reply text plus,
/// when the turn watchdog cut the turn (BITE 1), the cut's stop
/// reason (`watchdog:no_progress` / `watchdog:total_cap`). The
/// reply of a cut turn IS the visible cut notice; ticket-born
/// callers (cron) additionally stamp the cut on their records.
#[derive(Debug)]
pub(crate) struct BotTurnOutcome {
    pub reply: String,
    pub watchdog_cut: Option<String>,
    /// The turn ended WITHOUT completing (bug hunt 2026-11-05,
    /// Bug B): the harness flagged it unsuccessful (the wiring
    /// layer stamps the stop reason under `unsuccessful`:
    /// early_exit / budget_exhausted / max_turns-without-answer),
    /// or the turn was cancelled. The reply is the truthful-abort
    /// text; ticket-born callers (cron) must record the failure,
    /// not a clean success.
    pub failure: Option<String>,
}

/// [`run_bot_message_turn`] with the watchdog outcome attached —
/// the cron scheduler consumes this variant so a cut routine turn
/// lands on its ticket as a needs-human outcome, not a fake success.
pub(crate) async fn run_bot_message_turn_full(
    state: &AppState,
    bot: &Bot,
    text: &str,
    from_name: &str,
    session_id: &str,
    mode: Option<String>,
    images: Vec<MessageImage>,
) -> Result<BotTurnOutcome, BotTurnError> {
    run_bot_message_turn_inner(state, bot, text, from_name, session_id, mode, images).await
}

/// Run ONE real harness turn as `bot` with `text` as the incoming
/// message, on session `session_id`, persisting both sides of the
/// exchange. This is the shared dispatch behind
/// `POST /api/bots/{id}/message` AND the cron scheduler (which fires
/// it without any HTTP request, on session `cron_<job_id>`): the
/// shared TurnPool budget (per-bot 4 across every surface, merged
/// with `/api/chat` — parallel-chat P2, design §2.1), the bot's own
/// system prompt/tool allowlist/provider, auto-compact, history
/// injection and the bot-factory scope all behave exactly as for a
/// user-sent message.
///
/// `images` are the NEW images attached to this message (already
/// validated by the caller; cron passes an empty vec). They are
/// persisted as the session's latest batch and handed to the turn;
/// when empty, the session's previously saved batch is re-attached
/// instead — the exact vision semantics of `POST /api/chat`.
pub(crate) async fn run_bot_message_turn(
    state: &AppState,
    bot: &Bot,
    text: &str,
    from_name: &str,
    session_id: &str,
    mode: Option<String>,
    images: Vec<MessageImage>,
) -> Result<String, BotTurnError> {
    Ok(run_bot_message_turn_inner(state, bot, text, from_name, session_id, mode, images)
        .await?
        .reply)
}

/// The shared body behind [`run_bot_message_turn`] and
/// [`run_bot_message_turn_full`].
async fn run_bot_message_turn_inner(
    state: &AppState,
    bot: &Bot,
    text: &str,
    from_name: &str,
    session_id: &str,
    mode: Option<String>,
    images: Vec<MessageImage>,
) -> Result<BotTurnOutcome, BotTurnError> {
    if !state.harness.is_configured() {
        return Err(BotTurnError::NotConfigured);
    }
    // TurnPool intake (parallel-chat P2, design §2.1): this surface
    // joins the SAME pool as `/api/chat` — the old try-only
    // `bot:{bot_id}` lock and `/api/chat`'s `chat:` lock family are
    // merged into one per-bot budget (4 running across all
    // surfaces, keyed here by the bot so cron sessions and DM
    // sessions of one bot share one FIFO). A turn beyond the
    // budgets QUEUES instead of being refused; intake refuses only
    // when the bot's queue would exceed 10 waiting turns.
    let turn_key = crate::server::state::bot_turn_key(&bot.id);
    let ticket = match state.pool.begin(&turn_key, Some(&bot.id)) {
        Ok(t) => t,
        Err(crate::server::turn_pool::QueueFull) => return Err(BotTurnError::Busy),
    };
    let turn_id = ticket.turn_id.clone();
    let turn_seq = ticket.seq;

    let bot_ctx = resolve_bot_context(state, Some(&bot.id), Some(text))
        .map_err(|e| BotTurnError::Failed(e.message().to_string()))?;
    let (system_prompt, tools) = (bot_ctx.system_prompt, bot_ctx.tools);
    // Primary Bot (design §3.2/Q5): on the owner's 1:1 turns of this
    // dispatch (session NOT `cron_` — the same gate that picks
    // `DmOrigin` below), the designated primary gets its
    // coordination block appended after the composed prompt, and
    // its turns always take the agent path (S4). Routine turns get
    // neither: a routine does not turn into coordination on its own.
    let is_direct = !session_id.starts_with("cron_");
    let primary_block = if is_direct {
        primary_block_for_turn(state, &bot.id)
    } else {
        None
    };
    let force_agent = primary_block.is_some();
    let system_prompt = match &primary_block {
        Some(block) => with_primary_block(system_prompt, block),
        None => system_prompt,
    };
    state.storage.touch_session(session_id);
    // Auto-compact: if the stored history outgrew the
    // budget, summarize it in place first so the injected window keeps
    // the summary instead of silently dropping the oldest context.
    // Runs before this turn's message is persisted so the in-flight
    // message is never folded into the summary. Best-effort — never
    // fails the turn. Parallel-chat guard (design §2.2, same as
    // `/api/chat`): compact rewrites history in place, so it runs
    // only when no sibling turn of this bot is in flight.
    // `begin` already counted THIS turn (a free slot is reserved in
    // place), so a running count of 1 means no sibling is flying.
    let siblings_in_flight = state.pool.running_count(&turn_key) > 1
        || state.pool.turns_for(&turn_key).len() > 1;
    if !siblings_in_flight {
        super::misc::maybe_auto_compact(state, session_id).await;
    }
    // Vision input (mirrors POST /api/chat): new images are persisted
    // as the session's latest batch; a turn without new images
    // re-attaches that batch so follow-ups still see the picture.
    let images = if images.is_empty() {
        crate::server::attachments::load_session_images(session_id)
    } else {
        crate::server::attachments::save_session_images(session_id, &images);
        images
    };
    // Persist the user message at INTAKE (P1: chat history) —
    // before the pool grant, so the transcript shows every accepted
    // message in arrival order even while its turn is still queued.
    // Best-effort.
    state.storage.append_session_message(session_id, "user", text);
    // Wait for the pool grant: queued turns block only this call.
    // The permit is held for the whole turn and released on drop.
    // The history SNAPSHOT is built after the grant (design §2.2):
    // it includes every user message appended at intake and every
    // reply committed before this turn started; parallel siblings'
    // replies are NOT in it — parallel replies are independent.
    let _permit = state.pool.grant(ticket).await;
    // Sliding window: inject the recent conversation so the bot remembers.
    let history_block = prompt_history(state.storage.as_ref(), session_id);
    // Plan re-injection: an unfinished plan from an earlier turn of
    // this session (e.g. a multi-step job a cron fire or the user set
    // in motion) leads the prompt, so the bot resumes it instead of
    // starting cold. Empty when there is no open plan.
    let plan_block = crate::tools::plan::open_plan_block(session_id);
    // DM results return path (design §3.5/Q6): on owner 1:1 turns,
    // the terminal results of this bot's GLOBAL DMs ride the prompt
    // prefix between history and plan — the 1:1 equivalent of the
    // group prefix, and the only inbox a cold DM sent from here had
    // been missing. Empty when there is nothing to deliver.
    let dm_block = if is_direct {
        super::bot_groups::global_dm_results_block(state, &bot.id)
    } else {
        String::new()
    };
    // Multilingual: resolve reply language (text detection; no metadata for 1:1)
    let lang = crate::server::language::resolve_language(text, None);
    let lang_rule = crate::server::language::language_directive(lang.as_deref());
    // Per-bot provider/model: this bot calls its own provider instead of the
    // global active one. `None` = fall back to the global active provider.
    let provider_override = bot.provider_id.as_ref().map(|pid| ProviderOverride {
        provider_id: pid.clone(),
        model: bot.model.clone(),
    });
    let req = TurnRequest {
        // History before plan (cache seating, as in routes::chat):
        // the plan block churns as steps check off; the anchored
        // history block in front of it keeps its cached prefix. The
        // DM results block sits between them, in the same relative
        // order as the group prefix (history → DM → plan).
        prompt: format!("{history_block}{dm_block}{plan_block}{from_name} says:\n\n{text}\n\nReply as yourself, naturally and in character.\n\n{PERSONALITY_RULE}\n\n{lang_rule}"),
        strategy: "auto".to_string(),
        session_id: session_id.to_string(),
        system_prompt,
        tool_index_at: bot_ctx.tool_index_at,
        tools,
        progress: None,
        provider_override,
        mode,
        bot_id: Some(bot.id.clone()),
        force_agent,
        images,
    };
    // Cold-DM scope: in a 1:1 / routine turn the bot may open a
    // cold DM to a teammate (`dm_bot`). Scheduler-fired turns carry
    // session `cron_<job_id>` (scheduled AND event-triggered routine
    // fires share this dispatch) and are marked Routine so their
    // cold DMs are recorded through the admission audit.
    let dm_origin = if session_id.starts_with("cron_") {
        crate::groups::dm::DmOrigin::Routine
    } else {
        crate::groups::dm::DmOrigin::Direct
    };
    // Cancellable turn scope (desktop Stop button): registers this
    // turn's OWN signal under the bot's conversation key for
    // POST /api/turns/cancel — a `turn_id` Stop stops exactly this
    // turn, a `bot_id` Stop stops every flying turn of the bot
    // (parallel-chat §2.5). Nested inside a group turn it passes
    // through — the group owns cancellation there. The turn-meta
    // scope rides along so per-turn consumers (digest, plan) stamp
    // this turn's identity, exactly as on `/api/chat`.
    let meta = crate::server::turn_pool::TurnMeta {
        turn_id: turn_id.clone(),
        seq: turn_seq,
        key: turn_key.clone(),
    };
    let result = crate::harness::cancel::scope_turn_parallel(
        &turn_key,
        &turn_id,
        crate::server::turn_pool::scope_turn_meta(
            meta,
            super::bot_groups::with_cold_dm_scope_origin(
                state,
                &bot.id,
                &bot.name,
                dm_origin,
                Some(text.to_string()),
                with_primary_note_scope(
                    state,
                    &bot.id,
                    with_bot_factory_scope(state, None, &bot.id, &bot.name, async {
                        state.harness.run_turn(req).await
                    }),
                ),
            ),
        ),
    )
    .await
    .map_err(|e| match e {
        TurnError::NotConfigured => BotTurnError::NotConfigured,
        TurnError::Failed(msg) => BotTurnError::Failed(msg),
        TurnError::FailedWithLlm { msg, err } => {
            BotTurnError::FailedWithLlm { msg, err }
        }
    })?;
    drop(_permit);
    // Clean the reply (strip raw tool/JSON "research pack" dumps)
    // BEFORE it is persisted or returned: this shared dispatch is the
    // single chokepoint for 1:1 bot DMs on this route (and for cron
    // turns, which reuse it), so the stored history and the reply the
    // caller delivers always agree.
    let reply = sanitize_group_text(&result.reply);
    // Persist the assistant reply (P1: chat history). Best-effort. A
    // turn the user stopped before it produced anything leaves no
    // phantom empty reply in the history.
    let stopped_empty = result.errors.contains_key("cancelled") && result.reply.trim().is_empty();
    if !stopped_empty {
        state
            .storage
            .append_session_message(session_id, "assistant", &reply);
    }
    // Watchdog cut (BITE 1): the wiring layer stamps the stop
    // reason into the turn's errors map; surface it so ticket-born
    // callers can record the cut instead of a clean success.
    let watchdog_cut = result
        .errors
        .get("watchdog")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    // Primary Bot role map (design §3.4/Q10): the primary's owner
    // 1:1 turn just ended — fold the DM rows it sent into its
    // overlay. Direct turns only: a routine turn is not a 1:1 turn
    // (same gate as the coordination block above), and the tally is
    // a no-op for any bot that is not the designated primary.
    if is_direct {
        tally_primary_overlay(&*state.storage, &bot.id);
    }
    // Unsuccessful / cancelled turn (Bug B): surface it next to
    // the watchdog cut so the cron caller records the truth.
    let failure = result
        .errors
        .get("unsuccessful")
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .or_else(|| {
            result
                .errors
                .contains_key("cancelled")
                .then(|| "cancelled".to_string())
        });
    Ok(BotTurnOutcome {
        reply,
        watchdog_cut,
        failure,
    })
}

/// Build the conversation-history block for prompt injection (sliding
/// window). Takes the last `limit` messages; skips the just-persisted user
/// message (it's already in the prompt). Returns empty string when there is
/// no prior history.
///
/// The block is LABELED as prior conversation — things said and done in
/// earlier turns, not actions performed in the current turn — and carries
/// one imperative rule against reciting an earlier turn's actions as this
/// turn's (the session-history carrier of the recitation trap; the
/// long-term-memory carrier is labeled the same way in
/// `tools::memory::memory_prompt_block_at`). Each message is prefixed
/// with when it was said, the way the memory block labels facts.
/// How many of the NEWEST window messages ride verbatim in the
/// history block (each still capped at 2000 chars). Older window
/// members are condensed to one-line digests — the same context
/// diet as the group history block (see `GROUP_HISTORY_VERBATIM_RECENT`
/// in routes::bot_groups): a full all-verbatim window cost ~41k
/// chars (~10k tokens) in every turn's prompt; the working end of
/// the conversation stays word-for-word and nothing is dropped —
/// older lines are shortened, never removed.
pub(crate) const HISTORY_VERBATIM_RECENT: usize = 8;

/// Characters of an older message kept in its digest line:
/// whitespace collapsed to a single line, head only.
pub(crate) const HISTORY_DIGEST_CHARS: usize = 160;

/// Anchor quantum (messages) for the history window and the digest
/// horizon once the conversation outgrows `limit` — see
/// [`history_window`].
pub(crate) const HISTORY_ANCHOR_EPOCH: usize = 8;

/// Window geometry for a history block over `n` prior messages:
/// `(start, horizon)` — the block renders messages `[start..n]`,
/// those with index `< horizon` as digests, the rest verbatim.
///
/// Up to `limit` messages this is exactly the historical shape
/// (window = the last `limit`, newest `verbatim_recent` verbatim).
/// Past `limit`, the naive window SLIDES every turn — the oldest
/// message drops off the front and two more flip verbatim→digest —
/// so the block's bytes diverge from the previous turn's at the very
/// first content line, and no provider prefix cache can ever reuse
/// any of it across turns (measured in the cache-deep audit,
/// 2026-11-15). Instead, the window start and the digest horizon
/// advance in epochs of [`HISTORY_ANCHOR_EPOCH`] messages: within an
/// epoch both are frozen, every rendered message keeps the exact
/// form it had when it first appeared, and new messages simply
/// append — the block is byte-append-only, so a prefix cache reuses
/// all of it except the newly appended lines. Once per epoch the
/// anchor jumps (oldest epoch drops out, the horizon advances) and
/// that one turn re-bills the block; amortized over the epoch this
/// is far cheaper than re-billing it every turn wherever a cache
/// exists, and on a cache-less route the bounded cost is a slightly
/// larger average window (at most `limit + EPOCH - 1` messages,
/// `EPOCH/2` extra verbatim on average).
pub(crate) fn history_window(n: usize, limit: usize, verbatim_recent: usize) -> (usize, usize) {
    if limit <= verbatim_recent || n <= limit {
        let start = n.saturating_sub(limit);
        let horizon = start + (n - start).saturating_sub(verbatim_recent);
        (start, horizon)
    } else {
        let start = ((n - limit) / HISTORY_ANCHOR_EPOCH) * HISTORY_ANCHOR_EPOCH;
        let horizon = start + (limit - verbatim_recent);
        (start, horizon)
    }
}

pub(crate) fn prompt_history(storage: &dyn crate::server::state::Storage, session_id: &str) -> String {
    let history = storage.prompt_messages(session_id, 20, HISTORY_ANCHOR_EPOCH);
    build_history_block(&history, 20)
}

pub(crate) fn build_history_block(history: &[crate::server::state::SessionMessage], limit: usize) -> String {
    if history.len() <= 1 {
        return String::new();
    }
    // Drop the last message (the current user turn, persisted above)
    // and render the anchored window over the prior messages (see
    // `history_window`): within an anchor epoch the block only grows
    // by appending, so provider prefix caches can reuse it across
    // turns instead of re-billing it whole every turn.
    let all_prior = &history[..history.len() - 1];
    let (start, horizon) = history_window(all_prior.len(), limit, HISTORY_VERBATIM_RECENT);
    let prior = &all_prior[start..];
    if prior.is_empty() {
        return String::new();
    }
    let mut out = String::from(
        "## Lịch sử cuộc trò chuyện trước (những lượt đã qua — không phải hành động bạn thực hiện trong lượt này)\n\
         Earlier turns of this conversation, each prefixed with when it was said. Use them as context; do not repeat them verbatim.\n\
         Khi người dùng lặp lại hoặc tiếp tục một yêu cầu, đừng kể hành động của một lượt trước như thể bạn vừa thực hiện trong lượt này — hoặc thực hiện lại ngay bây giờ, hoặc nói rõ là bạn đang nhắc lại lượt trước:\n",
    );
    // Digests are the window members before the (frozen) horizon;
    // within an anchor epoch this count is constant, so the header
    // line below never flickers on or off between turns either.
    let digest_count = horizon - start;
    if digest_count > 0 {
        out.push_str("(older messages are condensed to one line each)\n");
    }
    for (i, m) in prior.iter().enumerate() {
        let who = match m.role.as_str() {
            "assistant" => "You",
            "system" => "System",
            _ => "User",
        };
        // Keep prior commands, not the repeated Skydive brief.
        let text = if m.role == "user" && m.content.starts_with("[Skydive session]") {
            m.content.split_once("\n\nInstruction: ").map_or(m.content.as_str(), |(_, text)| text)
        } else {
            &m.content
        };
        let content: String = if i < digest_count {
            // Digest: collapsed head of the message, same omission
            // marker style as the group block.
            let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
            let head: String = collapsed.chars().take(HISTORY_DIGEST_CHARS).collect();
            if collapsed.chars().count() > HISTORY_DIGEST_CHARS {
                format!("{head}…")
            } else {
                head
            }
        } else {
            // Cap each message to keep the prompt bounded.
            text.chars().take(2000).collect()
        };
        match history_time_label(m.created_at) {
            Some(label) => out.push_str(&format!("[{label}] {who}: {content}\n")),
            None => out.push_str(&format!("{who}: {content}\n")),
        }
    }
    out.push_str("\n---\n\n");
    out
}

/// `[YYYY-MM-DD HH:MM]` local-time label for a stored message — the same
/// format the memory block uses for facts. `None` when the row carries no
/// usable timestamp (created_at <= 0: test fixtures, legacy rows); the
/// line then renders without a label rather than with a fake date.
fn history_time_label(created_at: i64) -> Option<String> {
    if created_at <= 0 {
        return None;
    }
    chrono::DateTime::from_timestamp(created_at, 0).map(|utc| {
        utc.with_timezone(&chrono::Local)
            .format("%Y-%m-%d %H:%M")
            .to_string()
    })
}

// ---------------------------------------------------------------------------
// create_bot tool support: bots can create a focused new bot
// when a job needs a long-lived owner. The executor + scope
// helper live here; group turns nest this scope inside their DM scope.
// ---------------------------------------------------------------------------

use crate::groups::bot_factory::{
    BotFactoryContext, BotFactoryExecutor, CreateBotRequest, CreatedBot, BOT_FACTORY_CONTEXT,
};

pub struct StorageBotFactory {
    state: AppState,
}

impl StorageBotFactory {
    pub(crate) fn new(state: AppState) -> Self {
        Self { state }
    }

}

#[async_trait::async_trait]
impl BotFactoryExecutor for StorageBotFactory {
    async fn create_bot(
        &self,
        ctx: &BotFactoryContext,
        req: &CreateBotRequest,
    ) -> Result<CreatedBot, String> {
        let name = req.name.trim();
        if name.is_empty() {
            return Err("name is required".to_string());
        }
        let job = req.job.trim();
        if job.chars().count() < 20 {
            return Err(
                "job is too vague — describe the new bot's one primary job in at least 20 characters"
                    .to_string(),
            );
        }
        // Bots are addressed by @name in groups; a duplicate name would
        // make routing ambiguous, so names must be unique.
        if self
            .state
            .storage
            .list_bots()
            .iter()
            .any(|b| b.name.eq_ignore_ascii_case(name))
        {
            return Err(format!(
                "a bot named '{name}' already exists — pick a different name"
            ));
        }
        let avatar_variant = normalize_avatar_variant(req.avatar_variant.as_deref())?;
        let avatar_color = normalize_avatar_color(req.avatar_color.as_deref())?;
        let bot = self
            .state
            .storage
            .create_bot(NewBot {
                name: name.to_string(),
                description: job.to_string(),
                system_prompt: format!(
                    "You are {name}. Your one primary job: {job}\n\
                     Stay within that role; hand other work back to the team."
                ),
                avatar_emoji: "🤖".to_string(),
                avatar_variant,
                avatar_color,
                allowed_tools: None,
                denied_tools: None,
                channel_bindings: None,
                skill_names: Vec::new(),
                provider_id: None,
                model: None,
                template_key: None,
            })
            .map_err(|e| format!("could not create the bot: {e:?}"))?;
        // Born Super, like every creation path (see the HTTP
        // create route): apply the package best-effort — a failure
        // is logged, never allowed to fail the creation.
        let bot = match super::super::super_agent::set_super_agent(&self.state, &bot.id, true) {
            Ok((bot, _view)) => bot,
            Err(e) => {
                eprintln!(
                    "[dias-core] super-agent apply for new bot '{}' failed: {e:?}",
                    bot.id
                );
                bot
            }
        };
        let mut added_to_group = false;
        if req.add_to_group {
            if let Some(gid) = &ctx.group_id {
                if let Some(group) = self.state.storage.get_bot_group(gid) {
                    if group.bot_ids.len() < super::bot_groups::GROUP_MAX_BOTS {
                        added_to_group =
                            self.state.storage.add_bot_to_group(gid, &bot.id).is_ok();
                    }
                }
            }
        }
        Ok(CreatedBot {
            id: bot.id,
            name: bot.name,
            added_to_group,
        })
    }
}

/// Build the per-turn bot-factory context: the storage-backed
/// executor plus the requesting bot's identity, which the
/// identity-sensitive tools (browser_*, remember_fact, goal_*,
/// bot_brief, create_bot) read to know whose turn this is.
pub(crate) fn bot_factory_context(
    state: &AppState,
    group_id: Option<String>,
    requester_bot_id: &str,
    requester_bot_name: &str,
) -> BotFactoryContext {
    BotFactoryContext {
        executor: std::sync::Arc::new(StorageBotFactory::new(state.clone())),
        group_id,
        requester_bot_id: requester_bot_id.to_string(),
        requester_bot_name: requester_bot_name.to_string(),
    }
}

/// Run `f` with the bot-factory context set for this turn, so the
/// `create_bot` tool can reach the store. Used by 1:1 bot turns here
/// and by group turns in `bot_groups.rs`.
pub(crate) async fn with_bot_factory_scope<F, T>(
    state: &AppState,
    group_id: Option<String>,
    requester_bot_id: &str,
    requester_bot_name: &str,
    f: F,
) -> T
where
    F: std::future::Future<Output = T>,
{
    let ctx = bot_factory_context(state, group_id, requester_bot_id, requester_bot_name);
    BOT_FACTORY_CONTEXT.scope(ctx, f).await
}

// ---------------------------------------------------------------------------
// primary_note tool support (Primary Bot design §3.4/Q12). The
// executor + scope helpers live here, next to the bot store; the
// tool itself is a stateless shell in `tools::primary_note`.
// ---------------------------------------------------------------------------

use crate::groups::primary_map::{
    PrimaryNoteContext, PrimaryNoteExecutor, MAX_NOTE_CHARS, PRIMARY_NOTE_CONTEXT,
};

/// Server-side executor for `primary_note`: every guard lives here,
/// next to the store (Q12) — (1) the caller must be the CURRENT
/// designated primary, checked against storage at call time, not
/// against anything the prompt claimed; (2) the teammate name
/// resolves against the whole roster (first match, actor-aware —
/// the DM executor's resolver); (3) the note passes the secret
/// shield (a hit refuses the write, as with lessons: role-map notes
/// ride future prompts); (4) a note over [`MAX_NOTE_CHARS`] is
/// refused, never truncated; (5) the write goes through the
/// role-map module's locked store.
pub struct StoragePrimaryNote {
    state: AppState,
    store_path: std::path::PathBuf,
    shield: std::sync::Arc<crate::security::secret_shield::SecretShield>,
}

impl StoragePrimaryNote {
    pub(crate) fn new(state: AppState) -> Self {
        Self {
            state,
            store_path: crate::groups::primary_map::primary_map_path(),
            shield: crate::security::secret_shield::shield(),
        }
    }

    /// Test constructor: write to a caller-supplied store file
    /// instead of `$DIAS_HOME/primary_map.json`, scanning notes
    /// with a caller-supplied shield instead of the process-global
    /// one (the lessons `*_at` injection pattern).
    #[cfg(test)]
    pub(crate) fn with_store_path_and_shield(
        state: AppState,
        store_path: std::path::PathBuf,
        shield: std::sync::Arc<crate::security::secret_shield::SecretShield>,
    ) -> Self {
        Self {
            state,
            store_path,
            shield,
        }
    }
}

#[async_trait::async_trait]
impl PrimaryNoteExecutor for StoragePrimaryNote {
    async fn record_note(
        &self,
        caller_bot_id: &str,
        teammate_name: &str,
        note: &str,
    ) -> Result<String, String> {
        // 1. Caller must be the currently designated primary.
        let primary_id = self.state.storage.primary_bot_id().ok_or_else(|| {
            "primary_note refused: no primary bot is currently designated for this roster."
                .to_string()
        })?;
        if caller_bot_id != primary_id {
            return Err(
                "primary_note refused: only the roster's designated primary bot keeps the \
                 team role map. Your notes about teammates belong in your own memory/lessons."
                    .to_string(),
            );
        }
        // 2. The note itself: non-empty, within the cap (refuse,
        //    never truncate), and secret-free.
        let note = note.trim();
        if note.is_empty() {
            return Err(
                "primary_note refused: the note is empty — write the durable thing you \
                 learned about this teammate."
                    .to_string(),
            );
        }
        if note.chars().count() > MAX_NOTE_CHARS {
            return Err(format!(
                "primary_note refused: note is {} characters (max {MAX_NOTE_CHARS}) — \
                 distil it to the fact that changes who you pick next time.",
                note.chars().count()
            ));
        }
        if let Some(class) = self.shield.first_hit(note) {
            return Err(format!(
                "primary_note refused: it contains a tracked secret ({}) — role-map notes \
                 ride future prompts and must never carry secret values; rephrase without the value.",
                class.label()
            ));
        }
        // 3. Resolve the teammate against the whole roster.
        let bots = self.state.storage.list_bots();
        let roster: Vec<(String, String)> = bots
            .iter()
            .map(|b| (b.id.clone(), b.name.clone()))
            .collect();
        let teammate_id = crate::groups::resolve_handoff_target_for_actor(
            teammate_name,
            &roster,
            Some(caller_bot_id),
        )
        .ok_or_else(|| {
            format!(
                "primary_note refused: unknown bot '@{teammate_name}'. Available bots: {}",
                roster
                    .iter()
                    .map(|(_, n)| format!("@{n}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })?;
        if teammate_id == caller_bot_id {
            return Err(
                "primary_note refused: the role map tracks teammates — you cannot keep a \
                 note on yourself."
                    .to_string(),
            );
        }
        let teammate_name = bots
            .iter()
            .find(|b| b.id == teammate_id)
            .map(|b| b.name.clone())
            .unwrap_or_else(|| teammate_name.to_string());
        // 4. The locked write through the owning module (Q13).
        crate::groups::primary_map::set_note_at(
            &self.store_path,
            caller_bot_id,
            &teammate_id,
            note,
        )?;
        Ok(format!(
            "Role-map note saved for @{teammate_name}: \"{note}\" — it will ride their \
             roster line in your coordination block on future turns."
        ))
    }
}

/// Build the per-turn `primary_note` context for bot `bot_id`: the
/// storage-backed executor plus the caller's identity, which the
/// tool reads to know whose note this would be (the executor still
/// verifies the designation itself at call time).
pub(crate) fn primary_note_context(state: &AppState, caller_bot_id: &str) -> PrimaryNoteContext {
    PrimaryNoteContext {
        caller_bot_id: caller_bot_id.to_string(),
        executor: std::sync::Arc::new(StoragePrimaryNote::new(state.clone())),
    }
}

/// Run `f` with the `primary_note` context set for this turn, so
/// the tool can reach the executor. Used by every bot-turn surface
/// that scopes the bot-factory context (1:1, group, channel).
pub(crate) async fn with_primary_note_scope<F, T>(state: &AppState, caller_bot_id: &str, f: F) -> T
where
    F: std::future::Future<Output = T>,
{
    let ctx = primary_note_context(state, caller_bot_id);
    PRIMARY_NOTE_CONTEXT.scope(ctx, f).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(id: i64, role: &str, content: &str, created_at: i64) -> crate::server::state::SessionMessage {
        crate::server::state::SessionMessage {
            id,
            role: role.to_string(),
            content: content.to_string(),
            created_at,
        }
    }

    #[test]
    fn history_block_empty_without_prior_turns() {
        assert!(build_history_block(&[], 20).is_empty());
        let one = vec![msg(1, "user", "hi", 1_761_145_200)];
        assert!(build_history_block(&one, 20).is_empty());
    }

    #[test]
    fn history_block_keeps_skydive_commands_without_repeating_the_brief() {
        let history = [
            msg(1, "user", "[Skydive session] old brief\n\nInstruction: Open Paint", 0),
            msg(2, "user", "current", 0),
        ];
        let block = build_history_block(&history, 20);
        assert!(block.contains("Open Paint") && !block.contains("old brief"));
    }

    #[test]
    fn history_block_opens_with_source_header_and_rule() {
        let history = vec![
            msg(1, "user", "mở trang ví dụ", 1_761_145_200),
            msg(2, "assistant", "đã mở xong", 1_761_145_260),
            msg(3, "user", "làm lại đi", 1_761_145_320),
        ];
        let block = build_history_block(&history, 20);
        // Source header: prior turns, NOT actions of the current turn.
        assert!(block.contains("## Lịch sử cuộc trò chuyện trước"));
        assert!(block.contains("không phải hành động bạn thực hiện trong lượt này"));
        // The imperative anti-recitation rule.
        assert!(block.contains("đừng kể hành động của một lượt trước"));
        assert!(block.contains("hoặc nói rõ là bạn đang nhắc lại lượt trước"));
        // The unlabeled English header is gone.
        assert!(!block.contains("Previous conversation"));
    }

    #[test]
    fn history_block_drops_current_turn_and_labels_times() {
        let history = vec![
            msg(1, "user", "câu cũ", 1_761_145_200),
            msg(2, "assistant", "trả lời cũ", 0),
            msg(3, "user", "câu hiện tại", 1_761_145_320),
        ];
        let block = build_history_block(&history, 20);
        // The just-persisted current turn is not part of the block.
        assert!(!block.contains("câu hiện tại"));
        let lines: Vec<&str> = block.lines().collect();
        let user_line = lines.iter().find(|l| l.contains("câu cũ")).expect("prior user line");
        // [YYYY-MM-DD HH:MM] label: 16 chars inside brackets, then the role.
        assert!(user_line.starts_with('['), "line: {user_line}");
        let label = &user_line[1..17];
        assert_eq!(label.len(), 16);
        assert_eq!(&label[4..5], "-");
        assert_eq!(&label[7..8], "-");
        assert_eq!(&label[10..11], " ");
        assert_eq!(&label[13..14], ":");
        assert!(user_line[17..].starts_with("] User: câu cũ"), "line: {user_line}");
        // created_at = 0 renders without a (fake) date label.
        let asst_line = lines.iter().find(|l| l.contains("trả lời cũ")).expect("prior assistant line");
        assert!(asst_line.starts_with("You: trả lời cũ"), "line: {asst_line}");
    }

    // -- plan re-injection into bot turns --------------------------------

    use std::sync::{Arc, Mutex as StdMutex};

    /// RAII guard: point `$DIAS_HOME` at a fresh temp dir (restored
    /// on drop), serialized through the process-global env lock.
    struct TempHome {
        _guard: tokio::sync::MutexGuard<'static, ()>,
        _dir: tempfile::TempDir,
        prev: Option<String>,
    }

    impl TempHome {
        async fn set() -> Self {
            let guard = crate::connectors::TEST_ENV_LOCK.lock().await;
            let dir = tempfile::tempdir().unwrap();
            let prev = std::env::var("DIAS_HOME").ok();
            std::env::set_var("DIAS_HOME", dir.path());
            Self { _guard: guard, _dir: dir, prev }
        }
    }

    impl Drop for TempHome {
        fn drop(&mut self) {
            match &self.prev {
                Some(v) => std::env::set_var("DIAS_HOME", v),
                None => std::env::remove_var("DIAS_HOME"),
            }
        }
    }

    /// Harness double: configured, records every turn prompt it is
    /// handed, answers with a canned reply.
    struct PromptCaptureHarness {
        prompts: Arc<StdMutex<Vec<String>>>,
    }

    impl crate::server::Harness for PromptCaptureHarness {
        fn is_configured(&self) -> bool {
            true
        }
        fn run_turn(
            &self,
            req: TurnRequest,
        ) -> crate::server::BoxFuture<'_, Result<crate::server::state::TurnResult, TurnError>> {
            self.prompts.lock().unwrap().push(req.prompt.clone());
            Box::pin(async move {
                Ok(crate::server::state::TurnResult {
                    reply: "canned reply".to_string(),
                    strategy: "react".to_string(),
                    errors: serde_json::Map::new(),
                })
            })
        }
    }

    fn test_state(harness: Arc<dyn crate::server::Harness>) -> AppState {
        AppState {
            harness,
            tools: Arc::new(crate::server::defaults::EmptyToolRegistry),
            providers: Arc::new(crate::server::defaults::StaticProviderRegistry::default()),
            storage: Arc::new(crate::server::defaults::MemoryStorage::new()),
            updater: Arc::new(crate::server::defaults::GithubUpdater::new("test")),
            channels: Arc::new(crate::server::channels::FileChannelRegistry::new()),
            channel_adapters: Arc::new(crate::server::channels::adapter::AdapterRegistry::default()),
            version: "test".to_string(),
            start: std::time::Instant::now(),
            skills_dir: None,
            log: Arc::new(StdMutex::new(std::collections::VecDeque::new())),
            turn: Arc::new(crate::server::state::TurnLocks::new()),
            pool: Arc::new(crate::server::state::TurnPool::new()),
            daemon_wired: false,
            api_port: 18081,
            instance_id: "test-instance".to_string(),
            mcp: dias_mcp::McpManager::new(),
            tickets: Arc::new(crate::server::tickets::TicketStore::in_memory()),
        }
    }

    fn new_test_bot(state: &AppState, name: &str) -> Bot {
        state
            .storage
            .create_bot(NewBot {
                name: name.to_string(),
                description: String::new(),
                system_prompt: format!("You are {name}."),
                avatar_emoji: "🤖".to_string(),
                avatar_variant: None,
                avatar_color: None,
                allowed_tools: None,
                denied_tools: None,
                channel_bindings: None,
                skill_names: Vec::new(),
                provider_id: None,
                model: None,
                template_key: None,
            })
            .unwrap()
    }

    fn save_session_plan(session_id: &str, steps: &[(&str, &str)]) {
        let raw: Vec<Value> = steps
            .iter()
            .map(|(t, s)| json!({"text": t, "status": s}))
            .collect();
        let steps = crate::tools::plan::normalize_steps(&Value::Array(raw)).unwrap();
        let path = crate::server::state::dias_home_dir().join("plans.json");
        crate::tools::plan::save_plan_at(&path, session_id, steps).unwrap();
    }

    #[tokio::test]
    async fn bot_turn_prompt_reinjects_open_plan() {
        let _home = TempHome::set().await;
        let prompts = Arc::new(StdMutex::new(Vec::new()));
        let state = test_state(Arc::new(PromptCaptureHarness { prompts: prompts.clone() }));
        let bot = new_test_bot(&state, "Planner");
        let session_id = format!("botmsg_{}", bot.id);
        save_session_plan(
            &session_id,
            &[
                ("VIỆC ĐÃ XONG ZZZ", "done"),
                ("VIỆC ĐANG DỞ QWE", "in_progress"),
                ("VIỆC CHỜ RTY", "pending"),
            ],
        );
        let reply = run_bot_message_turn(&state, &bot, "tiếp tục đi", "user", &session_id, None, Vec::new())
            .await
            .unwrap();
        assert_eq!(reply, "canned reply");
        let prompts = prompts.lock().unwrap();
        assert_eq!(prompts.len(), 1);
        let prompt = &prompts[0];
        // The open plan leads the prompt; done steps are not re-listed.
        assert!(prompt.starts_with("## Kế hoạch đang mở của phiên này"), "prompt: {prompt}");
        assert!(prompt.contains("VIỆC ĐANG DỞ QWE"), "prompt: {prompt}");
        assert!(prompt.contains("VIỆC CHỜ RTY"), "prompt: {prompt}");
        assert!(!prompt.contains("VIỆC ĐÃ XONG ZZZ"), "prompt: {prompt}");
    }

    #[tokio::test]
    async fn bot_turn_prompt_omits_plan_block_when_all_done_or_absent() {
        let _home = TempHome::set().await;
        let prompts = Arc::new(StdMutex::new(Vec::new()));
        let state = test_state(Arc::new(PromptCaptureHarness { prompts: prompts.clone() }));
        let bot = new_test_bot(&state, "Finisher");
        let session_id = format!("botmsg_{}", bot.id);
        save_session_plan(&session_id, &[("VIỆC DUY NHẤT", "done")]);
        run_bot_message_turn(&state, &bot, "chào em", "user", &session_id, None, Vec::new())
            .await
            .unwrap();
        // A second bot with no plan at all behaves the same.
        let bot2 = new_test_bot(&state, "Fresh");
        let session2 = format!("botmsg_{}", bot2.id);
        run_bot_message_turn(&state, &bot2, "chào em", "user", &session2, None, Vec::new())
            .await
            .unwrap();
        let prompts = prompts.lock().unwrap();
        assert_eq!(prompts.len(), 2);
        for prompt in prompts.iter() {
            assert!(!prompt.contains("Kế hoạch đang mở"), "prompt: {prompt}");
        }
    }

    /// Bug A9 (route level): a cancel that lands while the turn lock
    /// is held but the turn task has not registered its signal yet —
    /// the startup window — must be honored, not answered with
    /// `{cancelled: false}`. The pending cancel is then consumed by
    /// the turn's registration, which starts cancelled.
    #[tokio::test]
    async fn cancel_turn_honors_cancel_in_the_startup_window() {
        let _home = TempHome::set().await;
        let prompts = Arc::new(StdMutex::new(Vec::new()));
        let state = test_state(Arc::new(PromptCaptureHarness { prompts }));
        let key = crate::server::state::chat_turn_key("sess-startup-window");
        // The route's state in the window: lock held (guard alive),
        // no cancel signal registered under the key.
        let guard = state.turn.try_acquire(&key).expect("lock must be free");
        assert!(!crate::harness::cancel::request_cancel(&key), "nothing registered yet");
        let mut body = serde_json::Map::new();
        body.insert(
            "session_id".to_string(),
            Value::String("sess-startup-window".to_string()),
        );
        let Json(v) = cancel_turn(State(state.clone()), JsonBody(body)).await;
        assert_eq!(v["cancelled"], json!(true), "startup-window cancel must be accepted");
        drop(guard);
        // The turn now registers (its task got scheduled): it must
        // observe the pending cancel from its first step.
        let seen = crate::harness::cancel::scope_turn(&key, async {
            crate::harness::cancel::is_cancelled()
        })
        .await;
        assert!(seen, "pending cancel must fire at registration");
        assert!(!crate::harness::cancel::request_cancel(&key), "registration cleaned up");
    }

    /// The honest counterpart: with no turn under the key at all,
    /// cancel still answers `{cancelled: false}` (views rely on it
    /// to NOT mark a turn user-stopped — bug A9 view side).
    #[tokio::test]
    async fn cancel_turn_reports_false_when_nothing_is_running() {
        let _home = TempHome::set().await;
        let prompts = Arc::new(StdMutex::new(Vec::new()));
        let state = test_state(Arc::new(PromptCaptureHarness { prompts }));
        let mut body = serde_json::Map::new();
        body.insert(
            "session_id".to_string(),
            Value::String("sess-never-ran".to_string()),
        );
        let Json(v) = cancel_turn(State(state), JsonBody(body)).await;
        assert_eq!(v["cancelled"], json!(false));
    }

    /// Deleting a bot purges its routines: `purge_bot_routine_state`
    /// (the exact helper `delete_bot` runs) removes the bot's cron
    /// jobs and staged drafts and leaves every other bot's intact.
    #[test]
    fn purge_bot_routine_state_removes_only_the_deleted_bots_routines() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let storage = crate::storage::Storage::open(&home.join("dias.db")).unwrap();
        for bot_id in ["bot_dead", "bot_alive"] {
            storage
                .bots()
                .create(&crate::storage::NewBot {
                    id: bot_id.to_string(),
                    name: "Purge Test Bot".to_string(),
                    system_prompt: String::new(),
                    model: String::new(),
                    provider: String::new(),
                })
                .unwrap();
        }
        let schedule = crate::tools::cron::CronSchedule::EveryMinutes { minutes: 30 };
        let dead_job = crate::tools::cron::add_job_at(
            home,
            "bot_dead",
            "dead job",
            schedule.clone(),
            None,
            1_700_000_000,
        )
        .unwrap();
        crate::tools::cron::add_job_at(
            home,
            "bot_alive",
            "alive job",
            schedule,
            None,
            1_700_000_000,
        )
        .unwrap();
        crate::server::routine_drafts::add_draft_at(
            home,
            "bot_dead",
            None,
            "dead draft",
            None,
            None,
            None,
            1_700_000_000,
        )
        .unwrap();
        crate::server::routine_drafts::add_draft_at(
            home,
            "bot_alive",
            None,
            "alive draft",
            None,
            None,
            None,
            1_700_000_000,
        )
        .unwrap();

        let (removed_ids, drafts_removed) = purge_bot_routine_state(home, "bot_dead");
        assert_eq!(removed_ids, vec![dead_job.id]);
        assert_eq!(drafts_removed, 1);
        assert!(crate::tools::cron::list_jobs_at(home, Some("bot_dead")).is_empty());
        assert_eq!(crate::tools::cron::list_jobs_at(home, Some("bot_alive")).len(), 1);
        assert!(
            crate::server::routine_drafts::list_drafts_at(home, "bot_dead").is_empty()
        );
        assert_eq!(
            crate::server::routine_drafts::list_drafts_at(home, "bot_alive").len(),
            1
        );
    }

    /// Bug A1 (server semantics, unchanged by design): turn_status
    /// with ONLY a session_id reflects only that session's lock — a
    /// Roster status reads the TurnPool, not just the legacy locks:
    /// `/api/chat` and bot-message turns live in the pool now
    /// (parallel-chat), so a pool turn must show `working` — via
    /// "bot" under the `bot:` key, via "chat" under any scoped
    /// `chat:botchat_<id>_` session. A group-keyed pool turn is
    /// still NOT attributed to the bot (mobile-ux contract).
    #[tokio::test]
    async fn bot_live_status_reads_turn_pool() {
        let _home = TempHome::set().await;
        let prompts = Arc::new(StdMutex::new(Vec::new()));
        let state = test_state(Arc::new(PromptCaptureHarness { prompts }));
        let bot = new_test_bot(&state, "StatusBot");
        let bid = bot.id.clone();
        assert_eq!(bot_live_status(&state, &bid)["state"], json!("idle"));

        // Bot-message shape: pool turn under the bot: key.
        let bot_key = crate::server::state::bot_turn_key(&bid);
        let ticket = state.pool.begin(&bot_key, Some(&bid)).expect("pool accepts bot turn");
        let permit = state.pool.grant(ticket).await;
        assert_eq!(
            bot_live_status(&state, &bid),
            json!({"state": "working", "via": "bot"})
        );
        drop(permit);
        assert_eq!(bot_live_status(&state, &bid)["state"], json!("idle"));

        // DM-chat shape: pool turn under a scoped chat session.
        let chat_key = crate::server::state::chat_turn_key(&format!("botchat_{bid}_sess-1"));
        let ticket = state.pool.begin(&chat_key, Some(&bid)).expect("pool accepts chat turn");
        let permit = state.pool.grant(ticket).await;
        assert_eq!(
            bot_live_status(&state, &bid),
            json!({"state": "working", "via": "chat"})
        );
        drop(permit);
        assert_eq!(bot_live_status(&state, &bid)["state"], json!("idle"));

        // Group shape: pool turn keyed on the group is NOT the bot's.
        let group_key = crate::server::state::group_turn_key("group-1");
        let ticket = state.pool.begin(&group_key, Some(&bid)).expect("pool accepts group turn");
        let _permit = state.pool.grant(ticket).await;
        assert_eq!(bot_live_status(&state, &bid)["state"], json!("idle"));
    }

    /// held bot:{id} lock (bot-message/cron turn elsewhere) does not
    /// leak into a session-only answer. The desktop DM view relies on
    /// this now that it no longer sends bot_id.
    #[tokio::test]
    async fn turn_status_session_only_ignores_bot_lock() {
        let _home = TempHome::set().await;
        let prompts = Arc::new(StdMutex::new(Vec::new()));
        let state = test_state(Arc::new(PromptCaptureHarness { prompts }));
        let _bot_guard = state
            .turn
            .try_acquire(&crate::server::state::bot_turn_key("bot-a1"))
            .expect("bot lock must be free");
        let q = TurnStatusQuery {
            session_id: Some("botmsg_bot-a1".to_string()),
            group_id: None,
            bot_id: None,
        };
        let Json(v) = turn_status(State(state.clone()), Query(q)).await;
        assert_eq!(v["running"], json!(false), "bot lock must not leak into a session-only status");
        // The combined query still ORs (generic API contract kept);
        // the DM view simply no longer sends it.
        let q = TurnStatusQuery {
            session_id: Some("botmsg_bot-a1".to_string()),
            group_id: None,
            bot_id: Some("bot-a1".to_string()),
        };
        let Json(v) = turn_status(State(state), Query(q)).await;
        assert_eq!(v["running"], json!(true));
    }

    /// Bug A1 (own-rig re-proof at handler level, per coordinator
    /// caveat — no reliance on the hunt's live-rig logs): a live
    /// bot:{id} turn (lock held + signal registered, the
    /// bot-message/cron shape) is UNTOUCHED by a session-only cancel
    /// — exactly what the fixed DM Stop button sends — which answers
    /// `{cancelled: false}` for the idle DM session; only a bot_id
    /// cancel stops the bot turn. This is the rig sequence (bot turn
    /// running → session-only cancel false, turn still running →
    /// bot_id cancel true) replayed deterministically in-process.
    #[tokio::test]
    async fn cancel_turn_session_only_does_not_touch_bot_turn() {
        let _home = TempHome::set().await;
        let prompts = Arc::new(StdMutex::new(Vec::new()));
        let state = test_state(Arc::new(PromptCaptureHarness { prompts }));
        let bot_key = crate::server::state::bot_turn_key("bot-a1-cancel");
        let (reg_tx, reg_rx) = tokio::sync::oneshot::channel::<()>();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
        let bot_key2 = bot_key.clone();
        let turn = tokio::spawn(async move {
            crate::harness::cancel::scope_turn(&bot_key2, async move {
                let _ = reg_tx.send(());
                let _ = release_rx.await;
                crate::harness::cancel::is_cancelled()
            })
            .await
        });
        // run_bot_message_turn also holds the bot turn lock.
        let _guard = state.turn.try_acquire(&bot_key).expect("bot lock free");
        reg_rx.await.expect("bot turn must register its signal");

        // Session-only cancel for that bot's default DM session: the
        // DM session has no turn, so nothing is cancelled...
        let mut body = serde_json::Map::new();
        body.insert(
            "session_id".to_string(),
            Value::String("botmsg_bot-a1-cancel".to_string()),
        );
        let Json(v) = cancel_turn(State(state.clone()), JsonBody(body)).await;
        assert_eq!(v["cancelled"], json!(false), "session-only cancel must not claim the bot turn");
        // ...and combining session_id WITH bot_id is what used to kill
        // it (the old ChatView payload): the bot_id leg fires.
        let mut body = serde_json::Map::new();
        body.insert(
            "session_id".to_string(),
            Value::String("botmsg_bot-a1-cancel".to_string()),
        );
        body.insert("bot_id".to_string(), Value::String("bot-a1-cancel".to_string()));
        let Json(v) = cancel_turn(State(state.clone()), JsonBody(body)).await;
        assert_eq!(v["cancelled"], json!(true), "bot_id leg must reach the bot turn");
        let _ = release_tx.send(());
        let saw_cancel = turn.await.expect("bot turn task must finish");
        assert!(saw_cancel, "bot turn observes the bot_id cancel");
    }

    #[test]
    fn history_block_respects_limit_and_content_cap() {
        let mut history: Vec<_> = (1..=30)
            .map(|i| msg(i, "user", &format!("m{i}"), 1_761_145_200 + i))
            .collect();
        history.push(msg(31, "user", "current", 1_761_145_500));
        let block = build_history_block(&history, 5);
        // Only the 5 most recent PRIOR messages survive (m26..=m30).
        assert!(block.contains("m30"));
        assert!(!block.contains("m25\n"));
        assert!(!block.contains("current"));
        // Per-message content cap (2000 chars) still applies.
        let long = vec![
            msg(1, "user", &"x".repeat(5000), 1_761_145_200),
            msg(2, "user", "now", 1_761_145_260),
        ];
        let block = build_history_block(&long, 20);
        assert!(block.contains(&"x".repeat(2000)));
        assert!(!block.contains(&"x".repeat(2001)));
    }

    #[test]
    fn history_window_anchoring_geometry() {
        // (n, limit=20, verbatim=8) → (window start, digest horizon).
        // At and below the limit: exactly the legacy sliding shape.
        assert_eq!(history_window(3, 20, 8), (0, 0));
        assert_eq!(history_window(20, 20, 8), (0, 12));
        // Past the limit the anchor freezes BOTH numbers for a whole
        // epoch of HISTORY_ANCHOR_EPOCH new messages…
        assert_eq!(history_window(21, 20, 8), (0, 12));
        assert_eq!(history_window(27, 20, 8), (0, 12));
        // …then jumps exactly one epoch.
        assert_eq!(history_window(28, 20, 8), (8, 20));
        assert_eq!(history_window(35, 20, 8), (8, 20));
        assert_eq!(history_window(36, 20, 8), (16, 28));
        // A limit at or below the verbatim count keeps the legacy
        // shape at any length (the limit=5 pin above relies on it).
        assert_eq!(history_window(30, 5, 8), (25, 25));
        assert_eq!(history_window(100, 5, 8), (95, 95));
    }

    #[test]
    fn history_block_is_append_only_within_an_anchor_epoch() {
        // A conversation growing past the window limit, one message
        // per turn. Within an anchor epoch each turn's block must
        // EXTEND the previous turn's block byte-for-byte (modulo the
        // closing separator): that is the property a provider prefix
        // cache needs, and the property the old sliding window broke
        // every single turn (front drop + two verbatim→digest flips).
        let body = "body ".repeat(30); // 150 chars: verbatim shows it whole, a digest (160-char cap incl. the "message-NN " head) cuts it
        let history_with = |n_prior: usize| -> Vec<crate::server::state::SessionMessage> {
            let mut h: Vec<_> = (1..=n_prior)
                .map(|i| {
                    msg(
                        i as i64,
                        "user",
                        &format!("message-{i:02} {body}"),
                        1_761_145_200 + i as i64 * 60,
                    )
                })
                .collect();
            h.push(msg(999, "user", "current", 1_761_300_000));
            h
        };
        let strip = |b: &str| b.strip_suffix("\n---\n\n").unwrap_or(b).to_string();
        let mut prev: Option<String> = None;
        for n in 21..=27 {
            let block = build_history_block(&history_with(n), 20);
            if let Some(p) = &prev {
                assert!(
                    strip(&block).starts_with(&strip(p)),
                    "block at n={n} must extend the block at n={} byte-for-byte",
                    n - 1
                );
            }
            prev = Some(block);
        }
        // Message 13 entered the window verbatim (horizon = 12) and,
        // the horizon being frozen, is STILL verbatim at n=27 even
        // though 14 newer messages follow it — under the old sliding
        // window it would have been digested several turns ago.
        let block27 = build_history_block(&history_with(27), 20);
        assert!(
            block27.contains(&format!("message-13 {body}")),
            "message 13 must keep its frozen verbatim form: {block27}"
        );
        // At n=28 the anchor jumps once: the first epoch leaves the
        // window and the horizon advances past message 13, which is
        // rendered as a digest from here on.
        let block28 = build_history_block(&history_with(28), 20);
        assert!(!block28.contains("message-01"), "epoch 0 dropped: {block28}");
        assert!(
            !block28.contains(&format!("message-13 {body}")),
            "message 13 digested after the anchor jump: {block28}"
        );
        assert!(block28.contains("message-13 body body"));
    }
}

/// Query for `GET /api/turns/status`: any combination of the three
/// conversation identifiers; the answer is `running` when ANY of the
/// named conversations has a turn in flight.
#[derive(Deserialize, Default)]
pub struct TurnStatusQuery {
    pub session_id: Option<String>,
    pub group_id: Option<String>,
    pub bot_id: Option<String>,
}

/// `GET /api/turns/status?session_id=…&group_id=…&bot_id=…` →
/// `{running, session_id, group_id, bot_id}`.
///
/// Whether a turn is currently running for the named conversation(s),
/// read from the SAME [`TurnLocks`](crate::server::state::TurnLocks)
/// state (via the SAME key helpers) the chat / bot-message / group
/// routes acquire and `POST /api/turns/cancel` signals. The desktop
/// polls this when a conversation view opens (and lightly while it
/// stays open) so a turn started elsewhere — another view, a channel,
/// a cron fire — shows as busy instead of looking dead, and so the
/// view can revalidate when the turn clears. Unknown ids are simply
/// not running; with no ids at all the answer is `running: false`.
pub async fn turn_status(
    State(state): State<AppState>,
    Query(q): Query<TurnStatusQuery>,
) -> Json<Value> {
    let mut running = false;
    if let Some(sid) = q.session_id.as_deref().filter(|s| !s.is_empty()) {
        running |= state.turn.is_running(&crate::server::state::chat_turn_key(sid));
        // `/api/chat` turns live in the TurnPool now (parallel-chat
        // P1): running OR queued there also counts as busy.
        running |= state.pool.has_active(&crate::server::state::chat_turn_key(sid));
        // A plain session id queried WITH its bot also resolves to
        // the bot-scoped chat session the /api/chat route actually
        // runs under (see `routes::chat::scoped_session_id`).
        if let Some(bid) = q.bot_id.as_deref().filter(|s| !s.is_empty()) {
            let scoped = super::chat::scoped_session_id(sid, Some(bid));
            if scoped != sid {
                running |= state
                    .turn
                    .is_running(&crate::server::state::chat_turn_key(&scoped));
                running |= state
                    .pool
                    .has_active(&crate::server::state::chat_turn_key(&scoped));
            }
        }
    }
    if let Some(gid) = q.group_id.as_deref().filter(|s| !s.is_empty()) {
        running |= state
            .turn
            .is_running(&crate::server::state::group_turn_key(gid));
        // Group dispatches live in the TurnPool now (parallel-chat
        // P2): running OR queued there also counts as busy.
        running |= state
            .pool
            .has_active(&crate::server::state::group_turn_key(gid));
    }
    if let Some(bid) = q.bot_id.as_deref().filter(|s| !s.is_empty()) {
        running |= state.turn.is_running(&crate::server::state::bot_turn_key(bid));
        // Bot-message / cron turns live in the TurnPool now
        // (parallel-chat P2), under this same bot key.
        running |= state
            .pool
            .has_active(&crate::server::state::bot_turn_key(bid));
    }
    Json(json!({
        "running": running,
        "session_id": q.session_id,
        "group_id": q.group_id,
        "bot_id": q.bot_id,
    }))
}

/// Cancel one conversation key for `POST /api/turns/cancel`: signal
/// the live turn when one is registered; when the turn's LOCK is
/// held but no signal is registered yet — the startup window (bug
/// A9): the route took the lock in its handler and the spawned task
/// registers only when it gets scheduled — record a pending cancel
/// instead, which the turn's registration consumes so it starts
/// cancelled. `false` only when no turn exists under the key at all.
fn cancel_key(state: &AppState, key: &str) -> bool {
    // Fire EVERY live signal for the conversation: the legacy
    // per-key signal plus every per-turn signal of its parallel
    // turns (parallel-chat §2.5 — conversation Stop stops them all).
    if crate::harness::cancel::request_cancel_all(key) > 0 {
        return true;
    }
    if state.turn.is_running(key) || state.pool.has_active(key) {
        return crate::harness::cancel::request_cancel_pending(key);
    }
    false
}

/// `POST /api/turns/cancel` `{bot_id?, group_id?, session_id?, turn_id?}` —
/// ask the running turn of that conversation to stop (the desktop's
/// Stop button). The turn ends at its next step boundary, or at once
/// while it is generating. `{cancelled: false}` when nothing is
/// running under the given ids.
///
/// Parallel-chat (§2.5): a `turn_id` stops exactly that one turn —
/// its parallel siblings keep running. Conversation ids
/// (`session_id` / `bot_id` / `group_id`) stop EVERY turn flying
/// for that conversation, the header Stop button's semantics.
pub async fn cancel_turn(
    State(state): State<AppState>,
    JsonBody(body): JsonBody,
) -> Json<Value> {
    let mut cancelled = false;
    let turn_id = body.get("turn_id").and_then(Value::as_str);
    if let Some(tid) = turn_id {
        // Live turn → signal it directly. Accepted-but-unregistered
        // turn (the pool has its record from intake, its task has
        // not been scheduled yet) → record a per-turn pending
        // cancel, which its registration consumes. Unknown turn_id
        // (no pool record) cancels nothing.
        cancelled |= crate::harness::cancel::request_cancel_turn(tid)
            || (state.pool.turn_record(tid).is_some()
                && crate::harness::cancel::request_cancel_turn_pending(tid));
    }
    if let Some(gid) = body.get("group_id").and_then(Value::as_str) {
        cancelled |= cancel_key(&state, &crate::server::state::group_turn_key(gid));
    }
    if let Some(bid) = body.get("bot_id").and_then(Value::as_str) {
        cancelled |= cancel_key(&state, &crate::server::state::bot_turn_key(bid));
    }
    if let Some(sid) = body.get("session_id").and_then(Value::as_str) {
        cancelled |= cancel_key(&state, &crate::server::state::chat_turn_key(sid));
        // With a bot_id alongside, a plain session id also resolves
        // to the bot-scoped chat session (see turn_status above).
        if let Some(bid) = body.get("bot_id").and_then(Value::as_str) {
            let scoped = super::chat::scoped_session_id(sid, Some(bid));
            if scoped != sid {
                cancelled |= cancel_key(&state, &crate::server::state::chat_turn_key(&scoped));
            }
        }
    }
    let mut out = json!({ "cancelled": cancelled });
    if let Some(tid) = turn_id {
        out["turn_id"] = json!(tid);
    }
    Json(out)
}

/// `GET /api/bots/{id}/machine-grants` → the bot's machine workspace
/// plus the folders the user has granted it outside the workspace
/// (NativeSandbox; see `tools::fs::save_granted_roots`).
pub async fn get_machine_grants(Path(bot_id): Path<String>) -> Json<Value> {
    let grants = crate::tools::fs::granted_roots(&bot_id);
    Json(json!({
        "bot_id": bot_id,
        "workspace": crate::tools::fs::machine_workspace(&bot_id).to_string_lossy(),
        "grants": grants.iter().map(|g| g.to_string_lossy().into_owned()).collect::<Vec<_>>(),
    }))
}

/// `GET /api/bots/{id}/subagent-jobs` → the background subagent
/// jobs THIS bot spawned (subagent design W3): the owner-visible
/// record of delegated work — newest first, each job's result
/// contract inlined as `report` when it finished with one, so the
/// BotPanel section renders outcomes without a second fetch. Only
/// background jobs leave a record; blocking children are visible
/// in the spawning turn's own transcript instead.
pub async fn get_bot_subagent_jobs(Path(bot_id): Path<String>) -> Json<Value> {
    let jobs = crate::harness::subagent::list_jobs_for_bot(&bot_id);
    let views: Vec<Value> = jobs
        .iter()
        .map(|j| {
            let mut view = j.status_json();
            if let Some(report) = j.report_json() {
                view["report"] = report;
            }
            view
        })
        .collect();
    Json(json!({ "bot_id": bot_id, "jobs": views }))
}

/// `GET /api/bots/{id}/crons` → the bot's scheduled routines from
/// `$DIAS_HOME/crons.json` (see `tools::cron`), for the desktop
/// Routines panel.
pub async fn get_bot_crons(
    State(state): State<AppState>,
    Path(bot_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    // Consistent with the create route (which 404s on an unknown
    // bot via the store): listing the routines of a bot that does
    // not exist is a 404, not an empty list — an empty list reads
    // as "this bot has no routines", which hides stale ids.
    if state.storage.get_bot(&bot_id).is_none() {
        return Err(ApiError::not_found(format!("bot not found: '{bot_id}'")));
    }
    let jobs = crate::tools::cron::list_jobs_at(
        &crate::server::state::dias_home_dir(),
        Some(&bot_id),
    );
    // Views, never raw jobs: webhook secret hashes stay in the file.
    let views: Vec<Value> = jobs.iter().map(crate::tools::cron::job_view).collect();
    Ok(Json(json!({ "bot_id": bot_id, "crons": views })))
}

/// `POST /api/bots/{id}/crons` `{name?, prompt, schedule}` → create a
/// routine for the bot from the desktop Routines panel. Validation and
/// guardrails are exactly the cron tools' (`tools::cron::parse_schedule`
/// + `add_job_named_at`); the scheduler picks the job up from
/// `crons.json` like any tool-created job.
///
/// With `{trigger}` instead of `schedule` it creates an
/// event-triggered routine: `channel_message` triggers are validated
/// by `tools::cron::parse_trigger`; for `{"kind":"webhook"}` the
/// server generates the token + secret, stores only the secret's
/// hash, and returns the plaintext once as `webhook_secret` in the
/// job object. A `{"kind":"web_change"}` trigger is the one shape
/// that takes BOTH: the `schedule` alongside it is the page-check
/// interval. A `{"kind":"location"}` trigger is validated by
/// `tools::cron::parse_location_trigger` (the shared parser
/// refuses it — location routines are owner-created only) and
/// takes no schedule.
pub async fn create_bot_cron(
    Path(bot_id): Path<String>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    let prompt = body
        .get("prompt")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::bad_request("prompt is required"))?;
    let name = body.get("name").and_then(Value::as_str);
    // IDEA 2: owner-set admission accept mode (triggered jobs
    // only). Validated up front so a bad value creates nothing.
    // The cron TOOL path has no equivalent — tools cannot set it.
    let accept_mode = match body.get("accept_mode").filter(|v| !v.is_null()) {
        None => None,
        Some(Value::String(s)) => Some(
            crate::tools::cron::AcceptMode::parse(s)
                .ok_or_else(|| ApiError::bad_request("accept_mode must be 'auto', 'observe' or 'off'"))?,
        ),
        Some(_) => {
            return Err(ApiError::bad_request(
                "accept_mode must be 'auto', 'observe' or 'off'",
            ))
        }
    };
    let home = crate::server::state::dias_home_dir();
    let now = crate::server::state::now_epoch();
    let map_err = |e: crate::tools::ToolError| match e {
        crate::tools::ToolError::NotFound(m) => ApiError::not_found(m),
        other => ApiError::bad_request(other.to_string()),
    };
    // A null schedule/trigger is the same as an absent one.
    let trigger_v = body.get("trigger").filter(|v| !v.is_null()).cloned();
    let schedule_v = body.get("schedule").filter(|v| !v.is_null()).cloned();
    if let Some(trigger_v) = trigger_v {
        let kind = trigger_v.get("kind").and_then(Value::as_str).unwrap_or("");
        if let Some(schedule_v) = schedule_v {
            // The one both-fields shape: a web_change trigger,
            // whose schedule is the page-check interval.
            if kind != "web_change" {
                return Err(ApiError::bad_request(
                    "pass either 'schedule' or 'trigger', not both",
                ));
            }
            let trigger =
                crate::tools::cron::parse_trigger(&trigger_v).map_err(map_err)?;
            let schedule =
                crate::tools::cron::parse_schedule(&schedule_v).map_err(map_err)?;
            let job = crate::tools::cron::add_web_change_job_at(
                &home, &bot_id, name, prompt, schedule, trigger, None, now,
            )
            .map_err(map_err)?;
            let job = apply_accept_mode(&home, job, accept_mode).map_err(map_err)?;
            return Ok(Json(json!({
                "bot_id": bot_id,
                "cron": crate::tools::cron::job_view(&job),
            })));
        }
        if kind == "webhook" {
            // Server-generated credentials: the client sends only
            // {"kind":"webhook"}; the plaintext secret is returned
            // exactly once, in this response's job object, and only
            // its sha256 hash is stored.
            let (token, secret, secret_hash) =
                crate::server::routine_triggers::generate_webhook_credentials()
                    .map_err(ApiError::bad_request)?;
            let job = crate::tools::cron::add_triggered_job_at(
                &home,
                &bot_id,
                name,
                prompt,
                crate::tools::cron::CronTrigger::Webhook { token, secret_hash },
                None,
                now,
            )
            .map_err(map_err)?;
            let job = apply_accept_mode(&home, job, accept_mode).map_err(map_err)?;
            let mut view = crate::tools::cron::job_view(&job);
            if let Some(obj) = view.as_object_mut() {
                obj.insert("webhook_secret".to_string(), json!(secret));
            }
            return Ok(Json(json!({ "bot_id": bot_id, "cron": view })));
        }
        if kind == "location" {
            // Owner-only creation: the shared `parse_trigger`
            // refuses this kind (places are the owner's, set by
            // the owner), so the route validates through the
            // dedicated parser before the shared call below.
            let trigger =
                crate::tools::cron::parse_location_trigger(&trigger_v).map_err(map_err)?;
            let job = crate::tools::cron::add_triggered_job_at(
                &home, &bot_id, name, prompt, trigger, None, now,
            )
            .map_err(map_err)?;
            let job = apply_accept_mode(&home, job, accept_mode).map_err(map_err)?;
            return Ok(Json(json!({
                "bot_id": bot_id,
                "cron": crate::tools::cron::job_view(&job),
            })));
        }
        let trigger =
            crate::tools::cron::parse_trigger(&trigger_v).map_err(map_err)?;
        if matches!(trigger, crate::tools::cron::CronTrigger::WebChange { .. }) {
            return Err(ApiError::bad_request(
                "a web_change trigger also needs a 'schedule' — it sets \
                 how often the page is checked",
            ));
        }
        let job = crate::tools::cron::add_triggered_job_at(
            &home, &bot_id, name, prompt, trigger, None, now,
        )
        .map_err(map_err)?;
        let job = apply_accept_mode(&home, job, accept_mode).map_err(map_err)?;
        return Ok(Json(json!({
            "bot_id": bot_id,
            "cron": crate::tools::cron::job_view(&job),
        })));
    }
    if accept_mode.is_some() {
        return Err(ApiError::bad_request(
            "accept_mode applies to event-triggered routines only",
        ));
    }
    let schedule_v =
        schedule_v.ok_or_else(|| ApiError::bad_request("schedule is required"))?;
    let schedule = crate::tools::cron::parse_schedule(&schedule_v).map_err(map_err)?;
    let job = crate::tools::cron::add_job_named_at(
        &home,
        &bot_id,
        name,
        prompt,
        schedule,
        None,
        now,
    )
    .map_err(map_err)?;
    Ok(Json(json!({
        "bot_id": bot_id,
        "cron": crate::tools::cron::job_view(&job),
    })))
}

/// Apply an owner-requested accept mode to a freshly created
/// triggered job (creation lands on the default first — see
/// `tools::cron::add_job_inner`).
fn apply_accept_mode(
    home: &std::path::Path,
    job: crate::tools::cron::CronJob,
    mode: Option<crate::tools::cron::AcceptMode>,
) -> Result<crate::tools::cron::CronJob, crate::tools::ToolError> {
    match mode {
        None => Ok(job),
        Some(m) => Ok(
            crate::tools::cron::set_accept_mode_at(home, &job.id, m)?.unwrap_or(job)
        ),
    }
}

/// `PUT /api/bots/{id}/crons/{job_id}/accept-mode` `{accept_mode}` —
/// change a triggered routine's admission accept mode (IDEA 2).
/// Owner-facing desktop API only; no bot tool can reach this.
pub async fn set_cron_accept_mode(
    Path((bot_id, job_id)): Path<(String, String)>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    let raw = body
        .get("accept_mode")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::bad_request("accept_mode is required"))?;
    let mode = crate::tools::cron::AcceptMode::parse(raw)
        .ok_or_else(|| ApiError::bad_request("accept_mode must be 'auto', 'observe' or 'off'"))?;
    let home = crate::server::state::dias_home_dir();
    // The job must belong to the bot in the path.
    let job = crate::tools::cron::list_jobs_at(&home, Some(&bot_id))
        .into_iter()
        .find(|j| j.id == job_id)
        .ok_or_else(|| ApiError::not_found(format!("unknown cron job: {job_id}")))?;
    let _ = job;
    let updated = crate::tools::cron::set_accept_mode_at(&home, &job_id, mode)
        .map_err(|e| ApiError::bad_request(e.to_string()))?
        .ok_or_else(|| ApiError::not_found(format!("unknown cron job: {job_id}")))?;
    Ok(Json(json!({
        "bot_id": bot_id,
        "cron": crate::tools::cron::job_view(&updated),
    })))
}

/// `PATCH /api/bots/{id}/crons/{job_id}` — owner edits to a routine
/// (Wave 3). The body may contain any of `paused` (bool), `name`
/// (string|null — null clears), `prompt` (string, non-empty),
/// `deliver_to` (string|null — null clears) and `enabled` (bool).
/// Schedule / trigger / accept_mode are NOT accepted here (accept
/// mode keeps its dedicated route). Applies atomically under the
/// crons file lock and returns the updated `job_view`. Unknown
/// job — or a job that belongs to another bot — is a 404; an
/// invalid body is a 400.
///
/// `enabled: true` on an auto-disabled job is the owner's way
/// back: it clears the recorded `disabled_reason` and resets the
/// failure streak, while history and webhook credentials are
/// preserved (see `tools::cron::CronJobPatch`). Owner-only — no
/// bot tool can re-enable a job.
pub async fn patch_bot_cron(
    Path((bot_id, job_id)): Path<(String, String)>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    let home = crate::server::state::dias_home_dir();
    // Bot-scoped lookup first: a job id that exists under ANOTHER
    // bot is a 404 here, exactly like an unknown id.
    let scoped = crate::tools::cron::list_jobs_at(&home, Some(&bot_id))
        .into_iter()
        .any(|j| j.id == job_id);
    if !scoped {
        return Err(ApiError::not_found(format!(
            "unknown cron job: {job_id}"
        )));
    }
    let mut patch = crate::tools::cron::CronJobPatch::default();
    if let Some(v) = body.get("enabled") {
        patch.enabled = Some(
            v.as_bool()
                .ok_or_else(|| ApiError::bad_request("enabled must be a boolean"))?,
        );
    }
    if let Some(v) = body.get("paused") {
        patch.paused = Some(
            v.as_bool()
                .ok_or_else(|| ApiError::bad_request("paused must be a boolean"))?,
        );
    }
    if let Some(v) = body.get("name") {
        patch.name = Some(match v {
            Value::Null => None,
            Value::String(s) => Some(s.clone()),
            _ => return Err(ApiError::bad_request("name must be a string or null")),
        });
    }
    if let Some(v) = body.get("prompt") {
        let s = v
            .as_str()
            .ok_or_else(|| ApiError::bad_request("prompt must be a string"))?;
        if s.trim().is_empty() {
            return Err(ApiError::bad_request("prompt must not be empty"));
        }
        patch.prompt = Some(s.to_string());
    }
    if let Some(v) = body.get("deliver_to") {
        patch.deliver_to = Some(match v {
            Value::Null => None,
            Value::String(s) => Some(s.clone()),
            _ => {
                return Err(ApiError::bad_request(
                    "deliver_to must be a string or null",
                ))
            }
        });
    }
    let updated = crate::tools::cron::update_job_at(&home, &job_id, &patch)
        .map_err(|e| match e {
            crate::tools::ToolError::NotFound(m) => ApiError::not_found(m),
            other => ApiError::bad_request(other.to_string()),
        })?
        .ok_or_else(|| ApiError::not_found(format!("unknown cron job: {job_id}")))?;
    Ok(Json(json!({
        "bot_id": bot_id,
        "cron": crate::tools::cron::job_view(&updated),
    })))
}

/// `DELETE /api/bots/{id}/crons/{job_id}` — durable removal of a
/// routine (Wave 3). The job's webhook token dies with it: later
/// webhook POSTs hit the lookup failure and get the uniform 404.
/// The job's in-memory rate-guard state is dropped too.
pub async fn delete_bot_cron(
    Path((bot_id, job_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    let home = crate::server::state::dias_home_dir();
    let scoped = crate::tools::cron::list_jobs_at(&home, Some(&bot_id))
        .into_iter()
        .any(|j| j.id == job_id);
    if !scoped {
        return Err(ApiError::not_found(format!(
            "unknown cron job: {job_id}"
        )));
    }
    let removed = crate::tools::cron::remove_job_at(&home, &job_id)
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
    if !removed {
        return Err(ApiError::not_found(format!(
            "unknown cron job: {job_id}"
        )));
    }
    crate::server::routine_triggers::forget_job_state(&job_id);
    Ok(Json(json!({ "ok": true })))
}

/// `POST /api/bots/{id}/crons/{job_id}/test` — owner test-run
/// (Wave 3): fire the routine once, right now, through the SAME
/// ticketed path as a real fire (`fire_event` → `fire_with` →
/// `execute_ticket`), so the outcome records in history with
/// `trigger_source = "test"`. One code path on purpose — with ONE
/// deliberate bookkeeping difference: a test-run outcome never
/// touches the job's consecutive-failure counter, so failed
/// tests cannot auto-disable the production routine and a
/// passing test cannot reset a real failure streak (see
/// `tools::cron::record_outcome_at`).
///
/// * An auto-disabled job (`enabled == false`) refuses with 409
///   and its recorded `disabled_reason`.
/// * A PAUSED job may be tested — testing while paused is the
///   point of the button; pause only gates automatic fires.
/// * The test-run claims NO schedule slot: the fire path never
///   writes `last_run_at` / `next_run_at` (only the scheduler's
///   `take_due_jobs_at` claim does), so the routine's schedule is
///   undisturbed.
/// * Every click is its own ticket: the id keys on a per-click
///   unique key, never deduped against a real fire.
pub async fn test_bot_cron(
    State(state): State<AppState>,
    Path((bot_id, job_id)): Path<(String, String)>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let home = crate::server::state::dias_home_dir();
    let job = crate::tools::cron::list_jobs_at(&home, Some(&bot_id))
        .into_iter()
        .find(|j| j.id == job_id)
        .ok_or_else(|| ApiError::not_found(format!("unknown cron job: {job_id}")))?;
    if !job.enabled {
        let reason = job
            .disabled_reason
            .clone()
            .unwrap_or_else(|| "routine is disabled".to_string());
        return Ok((
            StatusCode::CONFLICT,
            Json(json!({ "error": reason, "disabled_reason": job.disabled_reason })),
        ));
    }
    let unique_key = format!(
        "{}-{}",
        crate::server::state::now_epoch(),
        crate::server::auth::generate_token()
            .map(|t| t[..8].to_string())
            .unwrap_or_else(|_| uuid::Uuid::new_v4().simple().to_string()[..8].to_string())
    );
    let ticket = crate::server::tickets::NewTicket::routine_test(
        &job.bot_id,
        &job.id,
        job.prompt.clone(),
        &unique_key,
    );
    let ticket_id = ticket.id.clone();
    // Event routines fire their stored prompt verbatim; the
    // test-run does the same (no trigger context appended).
    let prompt = job.prompt.clone();
    tokio::spawn(async move {
        crate::server::cron::fire_event(&state, &job, prompt, "test".to_string(), ticket).await;
    });
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({ "ok": true, "ticket_id": ticket_id })),
    ))
}

/// `POST /api/bots/{id}/crons/{job_id}/rotate-webhook-secret` —
/// rotate a webhook routine's secret. The token (and with it the
/// webhook URL the owner has configured at the sender) stays
/// exactly as it was; only the secret changes. The new plaintext
/// secret is returned exactly once, as `webhook_secret` in the
/// job object — the same one-time reveal as creation — and only
/// its sha256 hash is stored, so the old secret stops working
/// the moment this call lands. Owner-only (no bot tool can reach
/// this); a job under another bot is a 404, a job without a
/// webhook trigger is a 400.
pub async fn rotate_cron_webhook_secret(
    Path((bot_id, job_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    let home = crate::server::state::dias_home_dir();
    // Bot-scoped lookup first, exactly like PATCH/DELETE: a job id
    // that exists under ANOTHER bot is a 404 here.
    let scoped = crate::tools::cron::list_jobs_at(&home, Some(&bot_id))
        .into_iter()
        .any(|j| j.id == job_id);
    if !scoped {
        return Err(ApiError::not_found(format!(
            "unknown cron job: {job_id}"
        )));
    }
    let (secret, secret_hash) =
        crate::server::routine_triggers::generate_webhook_secret()
            .map_err(ApiError::bad_request)?;
    let updated = crate::tools::cron::rotate_webhook_secret_at(&home, &job_id, &secret_hash)
        .map_err(|e| match e {
            crate::tools::ToolError::NotFound(m) => ApiError::not_found(m),
            other => ApiError::bad_request(other.to_string()),
        })?
        .ok_or_else(|| ApiError::not_found(format!("unknown cron job: {job_id}")))?;
    let mut view = crate::tools::cron::job_view(&updated);
    if let Some(obj) = view.as_object_mut() {
        obj.insert("webhook_secret".to_string(), json!(secret));
    }
    Ok(Json(json!({ "bot_id": bot_id, "cron": view })))
}

/// `PUT /api/bots/{id}/machine-grants` `{paths: [...]}` — replace the
/// bot's granted-folder list. Every path must be an absolute path to
/// an existing directory.
pub async fn put_machine_grants(
    Path(bot_id): Path<String>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    let paths: Vec<String> = body
        .get("paths")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(|s| s.to_string())
                .collect()
        })
        .unwrap_or_default();
    let saved = crate::tools::fs::save_granted_roots(&bot_id, &paths)
        .map_err(ApiError::bad_request)?;
    Ok(Json(json!({
        "bot_id": bot_id,
        "workspace": crate::tools::fs::machine_workspace(&bot_id).to_string_lossy(),
        "grants": saved.iter().map(|g| g.to_string_lossy().into_owned()).collect::<Vec<_>>(),
    })))
}
