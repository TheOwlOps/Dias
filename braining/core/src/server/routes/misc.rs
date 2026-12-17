//! Remaining routes: logs, activity, sessions, channels/status, dag/status,
//! skills, and updates/check.

use std::collections::HashMap;

use axum::{
    extract::{Path, Query, State},
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};

use super::super::{
    now_epoch, parse_ts_iso,
    state::{AppState, ACTIVITY_FRESH_SEC, LOG_MAX},
    ApiError, JsonBody,
};

// ---------------------------------------------------------------------------
// GET /api/logs
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default)]
pub struct LogQuery {
    limit: Option<String>,
    offset: Option<String>,
}

fn as_int(s: Option<&String>, default: i64) -> i64 {
    s.and_then(|v| v.parse::<i64>().ok()).unwrap_or(default)
}

/// `GET /api/logs?limit&offset` → `{logs: [{ts, msg}], total, limit, offset}`.
/// Newest entries are last; `offset` counts back from the newest.
pub async fn logs(
    State(state): State<AppState>,
    Query(q): Query<LogQuery>,
) -> Json<Value> {
    let limit = as_int(q.limit.as_ref(), 50).clamp(1, LOG_MAX as i64) as usize;
    let offset = as_int(q.offset.as_ref(), 0).max(0) as usize;

    let log = state.log.lock().map(|g| g.clone()).unwrap_or_default();
    let total = log.len();
    let end = total.saturating_sub(offset);
    let start = end.saturating_sub(limit);
    let entries: Vec<Value> = log
        .range(start..end)
        .map(|e| json!({ "ts": e.ts, "msg": e.msg }))
        .collect();
    Json(json!({
        "logs": entries,
        "total": total,
        "limit": limit,
        "offset": offset,
    }))
}

// ---------------------------------------------------------------------------
// GET /api/activity
// ---------------------------------------------------------------------------

const ACTIVITY_KEYWORDS: &[&str] = &["tool_call", "thinking", "tool", "error", "fail"];

/// `GET /api/activity` → `{activities: [{id, timestamp, type, message, detail}], current}`.
///
/// Built from the in-memory gateway log buffer only (the trajectory/audit
/// file sources of the Python version need repo files this port does not
/// assume). Never invents events: no matches → empty activities + idle.
pub async fn activity(State(state): State<AppState>) -> Json<Value> {
    let log = state.log.lock().map(|g| g.clone()).unwrap_or_default();
    let mut activities: Vec<Value> = Vec::new();
    for (buf_idx, e) in log.iter().enumerate().filter(|(_, e)| {
        let low = e.msg.to_lowercase();
        ACTIVITY_KEYWORDS.iter().any(|k| low.contains(k))
    }) {
        let low = e.msg.to_lowercase();
        let act_type = if low.contains("error") || low.contains("fail") {
            "error"
        } else if low.contains("tool") {
            "tool_call"
        } else {
            "thinking"
        };
        let msg: String = e.msg.chars().take(160).collect();
        // Buffer index suffix: `ts` is second-precision, so two matching
        // entries in the same second would otherwise share an id.
        activities.push(json!({
            "id": format!("log-{}-{}", e.ts, buf_idx),
            "timestamp": e.ts,
            "type": act_type,
            "message": msg,
            "detail": e.msg,
        }));
    }
    // Keep the last 20, like Python's `matches[-20:]`.
    if activities.len() > 20 {
        activities.drain(..activities.len() - 20);
    }

    let now = now_epoch();
    let current = match activities.last() {
        Some(last) => {
            let ts = last["timestamp"].as_str().unwrap_or("");
            let fresh = parse_ts_iso(ts).map(|t| now - t <= ACTIVITY_FRESH_SEC).unwrap_or(false);
            if fresh {
                json!({
                    "type": last["type"],
                    "message": last["message"],
                    "started_at": last["timestamp"],
                })
            } else {
                json!({ "type": "idle", "message": "idle" })
            }
        }
        None => json!({ "type": "idle", "message": "idle" }),
    };
    Json(json!({ "activities": activities, "current": current }))
}

// ---------------------------------------------------------------------------
// GET /api/sessions
// ---------------------------------------------------------------------------

/// `GET /api/sessions` →
/// `{sessions: [{id, title, created_at, updated_at, message_count}], count}`.
///
/// Real listing from the SQLite sessions store (rows are created on the
/// first chat turn for a session id, newest activity first) — never
/// invented. `message_count` reflects the `messages` table; 1:1 bot turns
/// persist user + assistant messages (P1).
pub async fn sessions(State(state): State<AppState>) -> Json<Value> {
    let sessions = state.storage.list_sessions();
    Json(json!({ "sessions": sessions, "count": sessions.len() }))
}

/// `GET /api/sessions/{id}/messages` → `{messages: [{id, role, content,
/// created_at}], count}`.
///
/// Real persisted history for one session, oldest first. Session IDs are
/// namespaced per bot (`botmsg_<bot_id>`), so this only ever returns the
/// requesting bot's own history — a bot can never read another bot's
/// session through this endpoint.
/// `GET /api/plans/{session_id}` → 200 `{ok, session_id, plan}` —
/// the agent's current step plan for the session (null when none),
/// so the chat UI can restore the plan card on load.
pub async fn get_plan(Path(session_id): Path<String>) -> Json<Value> {
    let plan = crate::tools::plan::load_plan(&session_id);
    Json(json!({
        "ok": true,
        "session_id": session_id,
        "plan": plan.map(|p| json!({ "steps": p.steps, "updated_at": p.updated_at })),
    }))
}

#[derive(Deserialize, Default)]
pub struct SessionMessagesQuery {
    limit: Option<String>,
    offset: Option<String>,
    before: Option<String>,
}

pub async fn session_messages(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Query(q): Query<SessionMessagesQuery>,
) -> Json<Value> {
    let messages = state.storage.list_session_messages(&session_id);
    // No pagination params at all → exactly the historical response:
    // the full list, oldest first, with `count` = the full length.
    if q.limit.is_none() && q.offset.is_none() && q.before.is_none() {
        return Json(json!({ "messages": messages, "count": messages.len() }));
    }
    // Parameterized: keep only messages strictly older than the
    // `before` cursor (a message id; ids are monotonic insertion
    // order), then skip `offset`, then cap at `limit`. Invalid
    // values fall back the way the logs handler's `as_int` does —
    // unparseable `before`/`limit` mean "no bound", unparseable
    // `offset` means 0 — and negatives clamp to 0. `count` here is
    // the number of messages returned in THIS response.
    let before = as_int(q.before.as_ref(), i64::MAX);
    let offset = as_int(q.offset.as_ref(), 0).max(0) as usize;
    let limit = as_int(q.limit.as_ref(), i64::MAX).max(0) as usize;
    let page: Vec<Value> = messages
        .iter()
        .filter(|m| m.id < before)
        .skip(offset)
        .take(limit)
        .map(|m| serde_json::to_value(m).unwrap_or(Value::Null))
        .collect();
    let count = page.len();
    Json(json!({ "messages": page, "count": count }))
}

/// `GET /api/sessions/{id}/last-turn` → `{ok, session_id, digest}`.
///
/// The evidence digest of the session's most recent agent (ReAct)
/// turn — tools used, files/URLs touched, errors seen, subagents
/// spawned, plan progress — extracted mechanically from the turn's
/// recorded trajectory when it completed (see `server::digests`).
/// `digest` is `null` when no agent turn has been recorded for the
/// session (chitchat fast-path turns record none).
pub async fn session_last_turn(Path(session_id): Path<String>) -> Json<Value> {
    let digest = crate::server::digests::last_turn_digest(&session_id);
    Json(json!({ "ok": true, "session_id": session_id, "digest": digest }))
}

// ---------------------------------------------------------------------------
// History compaction (manual route + automatic trigger)
// ---------------------------------------------------------------------------

/// Auto-compact budget for a session's STORED history, in estimated
/// tokens. The injected history window is capped (last 20 messages),
/// so without compaction old context silently falls out of the window
/// as the stored history grows; compacting in place replaces it with a
/// summary that stays inside the window. The product plan's "~75% of
/// the context budget" is expressed against a ~32k-token history
/// budget: 24k estimated tokens is the trigger. This is the PRIMARY
/// due-ness signal (the manual route measures nothing but a turn
/// count, kept below as a floor).
pub(crate) const AUTO_COMPACT_TOKEN_THRESHOLD: usize = 24_000;

/// Minimum user+assistant messages before compaction may run at all —
/// the same floor the manual route has always enforced.
pub(crate) const AUTO_COMPACT_MIN_TURNS: usize = 10;

/// Messages that must exist beyond the compaction watermark before
/// auto-compact may fire again. Together with the token threshold
/// (a successful compaction drops the stored history to a single
/// ~1k-token summary, far below the threshold) this guarantees
/// compaction cannot run on every turn, and spaces out retries after
/// a failed summarization.
pub(crate) const AUTO_COMPACT_MIN_NEW_MESSAGES: usize = 10;

/// Rough token estimate for stored history: total content chars / 4,
/// the standard chars-per-token heuristic. Deliberately measured on
/// the full stored history, not the injected window.
pub(crate) fn estimate_history_tokens(
    history: &[crate::server::state::SessionMessage],
) -> usize {
    history.iter().map(|m| m.content.chars().count()).sum::<usize>() / 4
}

/// Pure auto-compact decision: is this session's stored history due
/// for compaction?
///
/// Due when ALL of these hold:
/// - at least [`AUTO_COMPACT_MIN_TURNS`] user/assistant messages
///   (the manual route's floor — below it summarization is refused);
/// - the estimated history size EXCEEDS [`AUTO_COMPACT_TOKEN_THRESHOLD`]
///   (at the threshold exactly is not due);
/// - the watermark does not already cover this history: either no
///   compaction was ever attempted, or at least
///   [`AUTO_COMPACT_MIN_NEW_MESSAGES`] messages exist beyond the
///   watermark (the id of the newest message the last attempt
///   covered).
pub(crate) fn auto_compact_due(
    history: &[crate::server::state::SessionMessage],
    watermark: Option<i64>,
) -> bool {
    let turns = history
        .iter()
        .filter(|m| m.role == "user" || m.role == "assistant")
        .count();
    if turns < AUTO_COMPACT_MIN_TURNS {
        return false;
    }
    if estimate_history_tokens(history) <= AUTO_COMPACT_TOKEN_THRESHOLD {
        return false;
    }
    match watermark {
        None => true,
        Some(w) => {
            history.iter().filter(|m| m.id > w).count() >= AUTO_COMPACT_MIN_NEW_MESSAGES
        }
    }
}

/// Outcome of one compaction run against stored history.
pub(crate) enum CompactOutcome {
    /// History was replaced by this summary text; `extracted_facts`
    /// is how many durable facts the post-compact memory extractor
    /// promoted into the owning bot's long-term memory (0 when the
    /// session has no owning bot, no LLM is configured, or nothing
    /// in the summary was worth keeping).
    Compacted { summary: String, extracted_facts: usize },
    /// Fewer than [`AUTO_COMPACT_MIN_TURNS`] user/assistant messages —
    /// nothing worth compacting (the manual route reports this as
    /// `{ok: false, reason}`).
    NotEnoughHistory,
}

/// The ONE compaction implementation, shared by the manual route and
/// the auto-compact trigger: summarize the session's stored history
/// with the LLM, then replace all messages with the summary (stored
/// as a single `system` message). The summary is namespaced to the
/// session, so no cross-bot leakage. Errors are the harness's
/// [`TurnError`](crate::server::state::TurnError), mapped by each
/// caller (route → HTTP status, trigger → log line).
pub(crate) async fn compact_session_history(
    state: &AppState,
    session_id: &str,
) -> Result<CompactOutcome, crate::server::state::TurnError> {
    use crate::server::state::{BotTools, TurnRequest};
    let messages = state.storage.list_session_messages(session_id);
    // Don't count system summaries toward the threshold.
    let turns = messages
        .iter()
        .filter(|m| m.role == "user" || m.role == "assistant")
        .count();
    if turns < AUTO_COMPACT_MIN_TURNS {
        return Ok(CompactOutcome::NotEnoughHistory);
    }
    // Build the transcript for summarization (cap each message).
    let mut transcript = String::new();
    for m in &messages {
        let who = match m.role.as_str() {
            "assistant" => "Assistant",
            "system" => "System",
            _ => "User",
        };
        let content: String = m.content.chars().take(1500).collect();
        transcript.push_str(&format!("{who}: {content}\n"));
    }
    let prompt = format!(
        "Summarize the following conversation concisely. Preserve: key facts, decisions, user preferences,          unresolved questions, and important context needed to continue naturally. Write in the same language          as the conversation. Keep it under 800 words.\n\nConversation:\n{transcript}\n\nSummary:"
    );
    let req = TurnRequest {
        prompt,
        strategy: "direct".to_string(),
        session_id: format!("compact_{session_id}"),
        system_prompt: Some(
            "You are a conversation summarizer. Output only the summary, no preamble.".to_string(),
        ),
        tool_index_at: None,
        tools: BotTools::Allow(vec![]),
        progress: None,
            provider_override: None,
        mode: None,
        bot_id: None,
        force_agent: false,
        images: Vec::new(),
    };
    let result = state.harness.run_turn(req).await?;
    let summary = result.reply.trim().to_string();
    // Replace history with the summary (atomic from the reader's perspective:
    // clear first, then write — a concurrent read sees either all or summary).
    state.storage.clear_session_messages(session_id);
    state.storage.append_session_message(
        session_id,
        "system",
        &format!("[Conversation summary]\n{summary}"),
    );
    // Self-improvement pass: compaction is where a session's detail
    // is about to be forgotten, so it is the one moment the system
    // itself (not the model's whim) promotes durable facts from the
    // summary into the owning bot's long-term memory. Best-effort by
    // contract — extraction NEVER fails the compaction that ran it.
    let extracted_facts = extract_memory_facts_after_compact(state, session_id, &summary).await;
    Ok(CompactOutcome::Compacted {
        summary,
        extracted_facts,
    })
}

// ---------------------------------------------------------------------------
// Post-compact memory extraction (self-improvement loop, step one)
// ---------------------------------------------------------------------------

/// Hard cap on facts one compaction may promote into long-term
/// memory. Compaction fires rarely and the summary is already a
/// concentrate, so a small cap keeps the memory store curated
/// instead of turning every long chat into a fact dump.
pub(crate) const MAX_EXTRACTED_FACTS_PER_COMPACT: usize = 5;

/// Longest fact the extractor accepts, mirroring
/// `tools::memory`'s `MAX_FACT_CHARS` (the store rejects longer
/// facts; an overlong candidate is dropped, never truncated
/// mid-sentence into a misleading "fact").
const EXTRACTED_FACT_MAX_CHARS: usize = 500;

/// Which bot owns this session, for memory attribution. Conventions
/// (see the routes that mint session ids): 1:1 bot chats are
/// `botmsg_<bot_id>`, bot DMs inside a group are
/// `botmsg_<group_id>_<bot_id>`, direct bot-to-bot DMs are
/// `botmsg_dm_<bot_id>`, scoped `/api/chat` sessions are
/// `botchat_<bot_id>_<client_id>` (see `routes::chat::scoped_session_id`),
/// and channel-runner chats are
/// `chan_<channel>_<chat_id>` with the bot coming from the channel's
/// auto-reply binding. The `botmsg_` cases are matched against the
/// REAL bot list (longest id wins) instead of string surgery, since
/// bot ids themselves contain underscores. Anything else (plain
/// bot-less `/api/chat` sessions) has no owning bot → extraction skips.
fn bot_id_for_session(state: &AppState, session_id: &str) -> Option<String> {
    if let Some(rest) = session_id.strip_prefix("botchat_") {
        // Scoped chat session: the owning bot is the id EMBEDDED as
        // the first segment (`botchat_<bot_id>_<client_id>`); match
        // against the real bot list, longest id wins.
        let mut best: Option<String> = None;
        for bot in state.storage.list_bots() {
            if rest.starts_with(&format!("{}_", bot.id))
                && best.as_ref().is_none_or(|b: &String| bot.id.len() > b.len())
            {
                best = Some(bot.id);
            }
        }
        return best;
    }
    if let Some(rest) = session_id.strip_prefix("botmsg_") {
        let mut best: Option<String> = None;
        for bot in state.storage.list_bots() {
            let hit = rest == bot.id
                || rest == format!("dm_{}", bot.id)
                || rest.ends_with(&format!("_{}", bot.id));
            if hit && best.as_ref().is_none_or(|b| bot.id.len() > b.len()) {
                best = Some(bot.id);
            }
        }
        return best;
    }
    if let Some(rest) = session_id.strip_prefix("chan_") {
        let channel = rest.split('_').next().unwrap_or("");
        if !channel.is_empty() {
            return state
                .channels
                .auto_reply_binding(channel)
                .map(|b| b.bot_id);
        }
    }
    // BBP routing-string form (§3.2): `chan:<channel>:<account>:<conversation>`
    // — the channel is the first colon-delimited segment. Additive:
    // new channel sessions attribute to the channel's bound bot just
    // like the legacy `chan_` form above.
    if let Some(rest) = session_id.strip_prefix("chan:") {
        let channel = rest.split(':').next().unwrap_or("");
        if !channel.is_empty() {
            return state
                .channels
                .auto_reply_binding(channel)
                .map(|b| b.bot_id);
        }
    }
    None
}

/// The extraction prompt: deliberately strict. The input is the
/// compaction SUMMARY (already distilled for "key facts, decisions,
/// user preferences"), and the output must be a bare JSON array —
/// anything else parses to zero facts rather than polluting memory.
pub(crate) fn build_memory_extraction_prompt(summary: &str) -> String {
    format!(
        "Extract durable facts worth remembering long-term from the conversation summary below.\n\n\
         Rules:\n\
         - Keep ONLY facts that stay useful across future conversations: user preferences, \
         decisions made, people's names and roles, project state, and how-to knowledge \
         specific to this user or project.\n\
         - Drop small talk, one-off requests, transient details, open questions, and \
         restatements of the same fact.\n\
         - Each fact is ONE short, self-contained sentence in the same language as the \
         summary, understandable on its own without the summary.\n\
         - At most {MAX_EXTRACTED_FACTS_PER_COMPACT} facts. Fewer is better than padding; \
         an empty list is a valid answer.\n\
         - Output ONLY a JSON array of strings — no prose, no code fences, no explanation.\n\n\
         Summary:\n{summary}\n\n\
         Facts (JSON array):"
    )
}

/// Parse the extractor's reply into candidate facts, defensively:
/// the outermost `[...]` span must parse as JSON; entries may be
/// plain strings or objects with a `fact`/`text` field; each
/// survivor is whitespace-collapsed and must be 3..=500 chars.
/// NO line-based fallback — unlike query plans, a junk reply here
/// must yield zero facts, because whatever survives is written into
/// long-term memory verbatim.
pub(crate) fn parse_extracted_facts(raw: &str) -> Vec<String> {
    let (Some(a), Some(b)) = (raw.find('['), raw.rfind(']')) else {
        return Vec::new();
    };
    if b <= a {
        return Vec::new();
    }
    let Ok(parsed) = serde_json::from_str::<Value>(&raw[a..=b]) else {
        return Vec::new();
    };
    let Some(items) = parsed.as_array() else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let s = match item {
                Value::String(s) => s.clone(),
                Value::Object(map) => map
                    .get("fact")
                    .or_else(|| map.get("text"))
                    .and_then(Value::as_str)?
                    .to_string(),
                _ => return None,
            };
            let clean = s.split_whitespace().collect::<Vec<_>>().join(" ");
            let n = clean.chars().count();
            (3..=EXTRACTED_FACT_MAX_CHARS).contains(&n).then_some(clean)
        })
        .collect()
}

/// After a successful compaction, promote durable facts from the
/// summary into the owning bot's long-term memory. Returns how many
/// facts were actually stored (after dedupe). BEST-EFFORT by
/// contract: no LLM configured, no owning bot, an LLM failure, or a
/// junk reply all yield 0 with a log line — extraction must never
/// fail (or delay the success of) the compaction that triggered it.
/// Provenance is the log line (session + bot + count); fact text
/// itself stays clean, indistinguishable from model-saved facts.
async fn extract_memory_facts_after_compact(
    state: &AppState,
    session_id: &str,
    summary: &str,
) -> usize {
    use crate::server::state::{BotTools, ProviderOverride, TurnRequest};
    if !state.harness.is_configured() {
        return 0;
    }
    let Some(bot_id) = bot_id_for_session(state, session_id) else {
        state.api_log(format!(
            "memory-extract: session {session_id} has no owning bot — skipped"
        ));
        return 0;
    };
    // Run the extractor on the BOT's configured provider/model when
    // it has an override, like its own turns do.
    let provider_override = state.storage.get_bot(&bot_id).and_then(|bot| {
        bot.provider_id.as_ref().map(|pid| ProviderOverride {
            provider_id: pid.clone(),
            model: bot.model.clone(),
        })
    });
    let req = TurnRequest {
        prompt: build_memory_extraction_prompt(summary),
        strategy: "direct".to_string(),
        session_id: format!("memextract_{session_id}"),
        system_prompt: Some(
            "You are a memory extraction engine. Output only a JSON array of strings, no preamble."
                .to_string(),
        ),
        tool_index_at: None,
        tools: BotTools::Allow(vec![]),
        progress: None,
        provider_override,
        mode: None,
        bot_id: Some(bot_id.clone()),
        force_agent: false,
        images: Vec::new(),
    };
    match state.harness.run_turn(req).await {
        Ok(result) => {
            let candidates = parse_extracted_facts(&result.reply);
            let stored = crate::tools::memory::add_extracted_facts(
                &bot_id,
                &candidates,
                MAX_EXTRACTED_FACTS_PER_COMPACT,
            );
            if stored > 0 {
                state.api_log(format!(
                    "memory-extract: session {session_id} bot {bot_id}: \
                     {stored} durable fact(s) promoted to long-term memory"
                ));
            }
            stored
        }
        Err(e) => {
            state.api_log(format!(
                "memory-extract: session {session_id} bot {bot_id} extraction failed: {e:?}"
            ));
            0
        }
    }
}

/// `POST /api/sessions/{id}/compact` → `{ok: true, summary, extracted_facts}`.
///
/// Compaction: summarizes the session's history with the LLM,
/// replaces all messages with the summary (stored as a `system` message).
/// Needs at least 10 messages; otherwise returns `{ok: false, reason}`.
/// The summary is namespaced to the session, so no cross-bot leakage.
/// `extracted_facts` counts the durable facts the post-compact
/// extractor promoted into the owning bot's long-term memory.
pub async fn compact_session(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if !state.harness.is_configured() {
        return Err(ApiError::new(
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "no LLM provider configured",
        ));
    }
    match compact_session_history(&state, &session_id).await {
        Ok(CompactOutcome::Compacted {
            summary,
            extracted_facts,
        }) => Ok(Json(json!({
            "ok": true,
            "summary": summary,
            "extracted_facts": extracted_facts,
        }))),
        Ok(CompactOutcome::NotEnoughHistory) => Ok(Json(json!({
            "ok": false,
            "reason": "not enough history to compact (need 10+ messages)"
        }))),
        Err(crate::server::state::TurnError::NotConfigured) => Err(ApiError::new(
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "no LLM provider configured",
        )),
        Err(crate::server::state::TurnError::Failed(msg)) => Err(ApiError::new(
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            format!("summarization failed: {msg}"),
        )),
        Err(crate::server::state::TurnError::FailedWithLlm { msg, .. }) => {
            Err(ApiError::new(
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                format!("summarization failed: {msg}"),
            ))
        }
    }
}

/// Auto-compact trigger, called from the chat/bot turn handlers
/// before the turn's user message is persisted and before the stored
/// history is read for injection, so a due session is compacted first
/// and the injected window carries the summary instead of silently
/// dropping the oldest context. (Running it before the append also
/// keeps the in-flight user message out of the summarization — the
/// manual route's whole-history replacement would otherwise fold it
/// into the summary and out of the stored history.)
///
/// Best-effort by design: the decision is pure ([`auto_compact_due`]),
/// the summarization is the shared [`compact_session_history`], and
/// any failure is logged, never surfaced — auto-compaction must not
/// break the turn that triggered it. The watermark is advanced to the
/// newest covered message BEFORE the attempt, so a failed
/// summarization is retried only after
/// [`AUTO_COMPACT_MIN_NEW_MESSAGES`] more messages arrive, not on
/// every turn.
pub(crate) async fn maybe_auto_compact(state: &AppState, session_id: &str) {
    let history = state.storage.list_session_messages(session_id);
    let watermark = state.storage.compact_watermark(session_id);
    if !auto_compact_due(&history, watermark) {
        return;
    }
    if let Some(newest) = history.last() {
        let _ = state.storage.set_compact_watermark(session_id, newest.id);
    }
    match compact_session_history(state, session_id).await {
        Ok(CompactOutcome::Compacted { .. }) => {
            state.api_log(format!(
                "auto-compact: session {session_id} history summarized"
            ));
        }
        Ok(CompactOutcome::NotEnoughHistory) => {}
        Err(e) => {
            state.api_log(format!(
                "auto-compact: session {session_id} summarization failed: {e:?}"
            ));
        }
    }
}

// ---------------------------------------------------------------------------
// GET /api/channels/status
// ---------------------------------------------------------------------------

/// `GET /api/channels/status` → `{channels: [{name, connected, detail}]}`.
/// Real state from the channel registry: Telegram reflects its saved
/// credential; platforms this build does not implement report an honest
/// `unsupported` detail — never "gateway daemon not wired".
pub async fn channels_status(State(state): State<AppState>) -> Json<Value> {
    let channels: Vec<Value> = state
        .channels
        .channel_ids()
        .iter()
        .map(|id| {
            let info = state.channels.info(id);
            let detail = match info.detail {
                Some(d) => json!(d),
                None => Value::Null,
            };
            json!({ "name": info.id, "connected": info.status == "connected", "detail": detail })
        })
        .collect();
    Json(json!({ "channels": channels }))
}

// ---------------------------------------------------------------------------
// GET /api/dag/status
// ---------------------------------------------------------------------------

/// `GET /api/dag/status` → `{nodes: [{id, name, status, dependencies}]}`.
/// Empty when the brain records no last-run state (the honest default).
pub async fn dag_status(State(state): State<AppState>) -> Json<Value> {
    Json(json!({ "nodes": state.harness.dag_nodes() }))
}

// ---------------------------------------------------------------------------
// GET /api/skills
// ---------------------------------------------------------------------------

/// `GET /api/skills` → `{skills: [{name, description, version, author, category, path}], count}`.
/// `category` is the folder name for a nested skill
/// (`<dir>/<category>/<name>/SKILL.md`) and `null` for a flat one.
/// Merged across the shipped skills dir and `$DIAS_HOME/skills` (user
/// installs win on name conflicts), read fresh every call — hot-reload.
pub async fn list_skills(State(_state): State<AppState>) -> Json<Value> {
    let skills: Vec<Value> = crate::tools::skills::list_installed_skills()
        .iter()
        .map(|s| {
            let path = crate::tools::skills::find_skill_dir(&s.name)
                .map(|d| d.join("SKILL.md"))
                .map(|full| {
                    std::env::current_dir()
                        .ok()
                        .and_then(|cwd| {
                            full.strip_prefix(&cwd).ok().map(|p| p.to_path_buf())
                        })
                        .unwrap_or(full)
                        .to_string_lossy()
                        .replace('\\', "/")
                })
                .unwrap_or_default();
            json!({
                "name": s.name,
                "description": s.description,
                "version": s.version,
                "author": s.author,
                "category": s.category,
                "path": path,
            })
        })
        .collect();
    Json(json!({ "skills": skills, "count": skills.len() }))
}

// ---------------------------------------------------------------------------
// Skill marketplace (the DiasMarketplace repo's skills.json)
// ---------------------------------------------------------------------------

/// One validated skill-marketplace entry, as served to the desktop.
#[derive(Debug, Clone, serde::Serialize, PartialEq)]
pub struct SkillMarketEntry {
    pub name: String,
    pub publisher: String,
    pub description: String,
    pub license: String,
    pub category: String,
    /// Git URL the existing skill pipeline clones.
    pub source: String,
    /// `"skill"` (single SKILL.md repo) or `"pack"` (repo of skills).
    pub kind: String,
}

/// Parse + validate a raw `skills.json` payload. Strict per entry:
/// a usable name (the pipeline's own sanitizer), an https git
/// source, and a known kind — anything else is dropped, never
/// served. Pure function: route tests pin the rules here.
pub fn parse_skill_marketplace(raw: &str) -> Vec<SkillMarketEntry> {
    let Ok(value) = serde_json::from_str::<Value>(raw) else {
        return Vec::new();
    };
    let Some(items) = value.get("skills").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items {
        let name = item.get("name").and_then(Value::as_str).unwrap_or("");
        if crate::tools::skills::sanitize_skill_name(name).is_err() {
            continue;
        }
        let source = item.get("source").and_then(Value::as_str).unwrap_or("");
        if !source.starts_with("https://") {
            continue;
        }
        let kind = item.get("kind").and_then(Value::as_str).unwrap_or("skill");
        if kind != "skill" && kind != "pack" {
            continue;
        }
        out.push(SkillMarketEntry {
            name: name.to_string(),
            publisher: item
                .get("publisher")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            description: item
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            license: item
                .get("license")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            category: item
                .get("category")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            source: source.to_string(),
            kind: kind.to_string(),
        });
    }
    out
}

/// `GET /api/skills/marketplace` → `{skills: [...], error?: string}`.
/// Fetches `skills.json` from the same first-party catalog base as
/// the MCP catalog (env-overridable for tests). A fetch/parse
/// failure NEVER breaks the Marketplace modal: it serves an empty
/// list plus the error string.
pub async fn skill_marketplace(State(_state): State<AppState>) -> Json<Value> {
    let base = dias_mcp::catalog_remote::catalog_base_url();
    let url = format!("{base}/skills.json");
    let client = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            return Json(json!({"skills": [], "error": format!("http client: {e}")}));
        }
    };
    match client.get(&url).send().await {
        Ok(resp) if resp.status().is_success() => match resp.text().await {
            Ok(text) => {
                let skills = parse_skill_marketplace(&text);
                Json(json!({"skills": skills}))
            }
            Err(e) => Json(json!({"skills": [], "error": format!("read failed: {e}")})),
        },
        Ok(resp) => {
            Json(json!({"skills": [], "error": format!("catalog returned HTTP {}", resp.status())}))
        }
        Err(e) => Json(json!({"skills": [], "error": format!("fetch failed: {e}")})),
    }
}

// ---------------------------------------------------------------------------
// Skill registry ("open like X": local-first index, social signals)
// ---------------------------------------------------------------------------

/// `GET /api/skills/registry` → `{skills: [...], count}`.
/// Trending-first ordering (installs, then rating). Query param `?q=` filters.
pub async fn skill_registry(
    State(_state): State<AppState>,
    axum::extract::Query(params): axum::extract::Query<HashMap<String, String>>,
) -> Json<Value> {
    use crate::tools::skills::search_registry;
    let q = params.get("q").map(String::as_str).unwrap_or("");
    let skills: Vec<Value> = search_registry(q)
        .iter()
        .map(|e| {
            json!({
                "name": e.name,
                "description": e.description,
                "version": e.version,
                "author": e.author,
                "source_url": e.source_url,
                "installs": e.installs,
                "rating": e.rating(),
                "rating_count": e.rating_count,
                "published_at": e.published_at,
            })
        })
        .collect();
    Json(json!({ "skills": skills, "count": skills.len() }))
}

/// `POST /api/skills/registry/publish` — body
/// `{name, author, source_url}` → 200 `{ok: true, skill}`.
/// Publishing is open: no central approval. The skill must be installed
/// locally and `source_url` must be a git URL.
pub async fn skill_registry_publish(
    State(_state): State<AppState>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    use crate::tools::skills::publish_to_registry;
    let name = body
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let author = body
        .get("author")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let source_url = body
        .get("source_url")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    match publish_to_registry(&name, &author, &source_url) {
        Ok(entry) => Ok(Json(json!({
            "ok": true,
            "skill": {
                "name": entry.name,
                "description": entry.description,
                "version": entry.version,
                "author": entry.author,
                "source_url": entry.source_url,
                "installs": entry.installs,
            },
        }))),
        Err(e) => Err(skill_tool_error(e)),
    }
}

/// `POST /api/skills/registry/rate` — body `{name, rating 1-5}` →
/// 200 `{ok: true, rating, rating_count}`.
pub async fn skill_registry_rate(
    State(_state): State<AppState>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    use crate::tools::skills::rate_registry_skill;
    let name = body
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let rating = body.get("rating").and_then(Value::as_u64).unwrap_or(0);
    match rate_registry_skill(&name, rating) {
        Ok(entry) => Ok(Json(json!({
            "ok": true,
            "name": entry.name,
            "rating": entry.rating(),
            "rating_count": entry.rating_count,
        }))),
        Err(e) => Err(skill_tool_error(e)),
    }
}

// ---------------------------------------------------------------------------
// Skill staging (install approval)
// ---------------------------------------------------------------------------

/// `GET /api/skills/staging` → `{skills: [{name, source, commit_sha,
/// staged_at, scan_verdict, scan_findings}], count}` — skills awaiting
/// user approval.
pub async fn skill_staging_list(State(_state): State<AppState>) -> Json<Value> {
    use crate::tools::skills::list_staged_skills;
    let skills: Vec<Value> = list_staged_skills()
        .iter()
        .map(|m| {
            json!({
                "name": m.name,
                "source": m.source,
                "commit_sha": m.commit_sha,
                "staged_at": m.staged_at,
                "scan_verdict": m.scan_verdict,
                "scan_findings": m.scan_findings,
            })
        })
        .collect();
    Json(json!({ "skills": skills, "count": skills.len() }))
}

/// `POST /api/skills/staging/{name}/approve` → installs the staged skill.
/// A `dangerous` scan verdict can never be approved.
pub async fn skill_staging_approve(
    State(_state): State<AppState>,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    use crate::tools::skills::approve_staged_skill;
    match approve_staged_skill(&name) {
        Ok(info) => Ok(Json(json!({
            "ok": true,
            "installed": true,
            "name": info.name,
            "description": info.description,
        }))),
        Err(e) => Err(skill_tool_error(e)),
    }
}

/// `POST /api/skills/staging/{name}/reject` → deletes staged files.
pub async fn skill_staging_reject(
    State(_state): State<AppState>,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    use crate::tools::skills::reject_staged_skill;
    match reject_staged_skill(&name) {
        Ok(()) => Ok(Json(json!({ "ok": true, "rejected": true }))),
        Err(e) => Err(skill_tool_error(e)),
    }
}

/// `GET /api/skills/{name}/readme` → 200 `{ok: true, name, content}`.
/// Returns the skill's SKILL.md so the UI can preview it.
pub async fn skill_readme(
    State(_state): State<AppState>,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    use crate::tools::skills::{find_skill_dir, sanitize_skill_name};
    let name = sanitize_skill_name(&name).map_err(skill_tool_error)?;
    let dir = find_skill_dir(&name)
        .ok_or_else(|| ApiError::not_found(format!("skill '{name}' not found")))?;
    let content = std::fs::read_to_string(dir.join("SKILL.md"))
        .map_err(|_| ApiError::not_found(format!("skill '{name}' has no readable SKILL.md")))?;
    Ok(Json(json!({ "ok": true, "name": name, "content": content })))
}

/// `POST /api/skills/install` — body `{source, name?}` → stages the skill
/// for installation (download + validate + security scan). Returns the
/// staging record including the scan verdict; the skill is NOT installed
/// until approved via `/api/skills/staging/{name}/approve`.
pub async fn skill_install(
    State(_state): State<AppState>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    use crate::tools::skills::{bump_registry_installs, load_registry, stage_skill};
    let source = body
        .get("source")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if source.is_empty() {
        return Err(ApiError::bad_request("source is required"));
    }
    let name_override = body
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty());
    // Resolve registry names to source URLs (same as the install_skill tool).
    let resolved: String = {
        use crate::tools::skills::sanitize_skill_name;
        use std::path::Path as StdPath;
        let looks_like_url = {
            let s = source.to_lowercase();
            s.starts_with("http://")
                || s.starts_with("https://")
                || s.starts_with("git@")
                || s.starts_with("ssh://")
                || s.ends_with(".git")
        };
        if !looks_like_url && !StdPath::new(&source).exists() && sanitize_skill_name(&source).is_ok() {
            match load_registry().into_iter().find(|e| e.name == source) {
                Some(entry) => entry.source_url,
                None => source.clone(),
            }
        } else {
            source.clone()
        }
    };
    let from_registry = resolved != source;
    match stage_skill(&resolved, name_override) {
        Ok(meta) => {
            if from_registry {
                bump_registry_installs(&meta.name);
            }
            Ok(Json(json!({
                "ok": true,
                "staged": true,
                "needs_approval": true,
                "name": meta.name,
                "source": meta.source,
                "commit_sha": meta.commit_sha,
                "scan_verdict": meta.scan_verdict,
                "scan_findings": meta.scan_findings,
            })))
        }
        Err(e) => Err(skill_tool_error(e)),
    }
}

/// `POST /api/skills/install-pack` — body `{source}` → stages EVERY skill
/// found in a git repo or local folder (root, subfolders, or `skills/`)
/// for approval. Per-member failures (invalid, dangerous, duplicates)
/// are reported in `skipped`, never fatal to the rest of the pack.
pub async fn skill_install_pack(
    State(_state): State<AppState>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    use crate::tools::skills::stage_skill_pack;
    let source = body
        .get("source")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if source.is_empty() {
        return Err(ApiError::bad_request("source is required"));
    }
    match stage_skill_pack(&source) {
        Ok(report) => Ok(Json(json!({
            "ok": true,
            "staged": true,
            "needs_approval": true,
            "staged_skills": report.staged.iter().map(|m| json!({
                "name": m.name,
                "source": m.source,
                "scan_verdict": m.scan_verdict,
                "scan_findings": m.scan_findings,
            })).collect::<Vec<_>>(),
            "skipped": report.skipped.iter().map(|s| json!({
                "dir": s.dir,
                "reason": s.reason,
            })).collect::<Vec<_>>(),
            "staged_count": report.staged.len(),
            "skipped_count": report.skipped.len(),
        }))),
        Err(e) => Err(skill_tool_error(e)),
    }
}

/// `POST /api/skills/staging/approve-all` → installs every staged skill.
/// `dangerous` verdicts are refused and reported in `failed`.
pub async fn skill_staging_approve_all(
    State(_state): State<AppState>,
) -> Json<Value> {
    use crate::tools::skills::approve_all_staged_skills;
    let (installed, failed) = approve_all_staged_skills();
    Json(json!({
        "ok": true,
        "installed": installed.iter().map(|s| s.name.clone()).collect::<Vec<_>>(),
        "failed": failed.iter().map(|(n, r)| json!({
            "name": n,
            "reason": r,
        })).collect::<Vec<_>>(),
        "installed_count": installed.len(),
        "failed_count": failed.len(),
    }))
}

/// `GET /api/knowledge` → `{documents: [{id, title, source, chunks,
/// added_at}], count}` — what the knowledge base currently holds.
pub async fn knowledge_list(State(_state): State<AppState>) -> Result<Json<Value>, ApiError> {
    match crate::tools::knowledge::list_knowledge() {
        Ok(docs) => {
            let documents: Vec<Value> = docs
                .iter()
                .map(|d| {
                    json!({
                        "id": d.id,
                        "title": d.title,
                        "source": d.source,
                        "chunks": d.chunks,
                        "added_at": d.added_at,
                    })
                })
                .collect();
            Ok(Json(json!({ "documents": documents, "count": documents.len() })))
        }
        Err(e) => Err(skill_tool_error(e)),
    }
}

/// `POST /api/knowledge/ingest` — body `{path}` → indexes a document
/// file or a whole folder into the knowledge base (same pipeline as the
/// `ingest_knowledge` tool). Re-ingesting a path replaces its old copy.
pub async fn knowledge_ingest(
    State(_state): State<AppState>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    let path = body
        .get("path")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if path.is_empty() {
        return Err(ApiError::bad_request("path is required"));
    }
    match crate::tools::knowledge::ingest_path(&path) {
        Ok(report) => Ok(Json(json!({
            "ok": true,
            "ingested": report.ingested,
            "skipped": report.skipped,
            "ingested_count": report.ingested.len(),
            "skipped_count": report.skipped.len(),
        }))),
        Err(e) => Err(skill_tool_error(e)),
    }
}

/// `DELETE /api/knowledge/{id}` → removes one document and its chunks.
pub async fn knowledge_delete(
    State(_state): State<AppState>,
    Path(id): Path<i64>,
) -> Result<Json<Value>, ApiError> {
    match crate::tools::knowledge::delete_knowledge_doc(id) {
        Ok(removed) => Ok(Json(json!({ "ok": true, "removed": removed }))),
        Err(e) => Err(skill_tool_error(e)),
    }
}

/// Map a skill [`ToolError`] to an [`ApiError`] with the right status.
fn skill_tool_error(e: crate::tools::ToolError) -> ApiError {
    use crate::tools::ToolError as TE;
    match e {
        TE::InvalidArgs(msg) => ApiError::bad_request(msg),
        TE::NotFound(msg) => ApiError::not_found(msg),
        TE::Blocked(msg) => ApiError::new(
            axum::http::StatusCode::FORBIDDEN,
            format!("blocked: {msg}"),
        ),
        other => ApiError::new(
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            other.to_string(),
        ),
    }
}

// ---------------------------------------------------------------------------
// GET /api/updates/check
// ---------------------------------------------------------------------------

/// `GET /api/updates/check` →
/// `{has_update, current_version, latest_version, download_url, release_notes, published_at}`.
/// Failure → 502 `{"error": ...}` (never a fabricated payload).
pub async fn updates_check(State(state): State<AppState>) -> Result<Json<Value>, ApiError> {
    match state.updater.check().await {
        Ok(info) => Ok(Json(json!(info))),
        Err(e) => {
            let e: String = e.chars().take(500).collect();
            Err(ApiError::new(
                axum::http::StatusCode::BAD_GATEWAY,
                e,
            ))
        }
    }
}

// ---------------------------------------------------------------------------
// Interactive report pages ("artifacts")
// ---------------------------------------------------------------------------

/// `GET /api/pages` → `{pages: [{title, slug, created_at, bytes}], count}`,
/// newest first.
pub async fn list_pages() -> Json<Value> {
    let pages: Vec<Value> = crate::tools::pages::list_pages()
        .iter()
        .map(|p| {
            json!({
                "title": p.title,
                "slug": p.slug,
                "created_at": p.created_at,
                "bytes": p.bytes,
            })
        })
        .collect();
    Json(json!({ "pages": pages, "count": pages.len() }))
}

/// `GET /api/pages/{slug}` → the page's HTML (`text/html`).
/// Unknown slug → 404.
pub async fn get_page(
    Path(slug): Path<String>,
) -> Result<axum::response::Response, ApiError> {
    use axum::response::IntoResponse;
    let html = crate::tools::pages::read_page_html(&slug)
        .ok_or_else(|| ApiError::not_found(format!("page not found: '{slug}'")))?;
    Ok(([(axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8")], html).into_response())
}

/// `DELETE /api/pages/{slug}` → 200 `{ok: true}`. Unknown slug → 404.
pub async fn delete_page(Path(slug): Path<String>) -> Result<Json<Value>, ApiError> {
    if !crate::tools::pages::delete_page(&slug) {
        return Err(ApiError::not_found(format!("page not found: '{slug}'")));
    }
    Ok(Json(json!({ "ok": true })))
}

// ---------------------------------------------------------------------------
// Sidebar order — one unified ordering for bots + groups in the sidebar
// ---------------------------------------------------------------------------

/// `GET /api/sidebar/order` → `{order: ["bot:<id>", "group:<id>", ...]}`.
/// Empty when the user has never reordered (UI falls back to its
/// default: groups first, then bots).
pub async fn sidebar_order(State(state): State<AppState>) -> Json<Value> {
    Json(json!({ "order": state.storage.sidebar_order() }))
}

/// `PUT /api/sidebar/order` `{order: [...]}` → `{ok: true, order}`.
/// Entries must be strings prefixed `bot:` or `group:` with a
/// non-empty id; invalid entries are dropped, duplicates removed
/// (first occurrence wins), and the list is capped at 500 entries so
/// a bad client cannot grow the kv store without bound.
pub async fn set_sidebar_order(
    State(state): State<AppState>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    let raw = body
        .get("order")
        .and_then(Value::as_array)
        .ok_or_else(|| ApiError::bad_request("order must be an array"))?;
    let mut order: Vec<String> = Vec::new();
    for item in raw {
        let Some(entry) = item.as_str() else { continue };
        let valid = (entry.starts_with("bot:") && entry.len() > 4)
            || (entry.starts_with("group:") && entry.len() > 6);
        if valid && !order.contains(&entry.to_string()) {
            order.push(entry.to_string());
        }
        if order.len() >= 500 {
            break;
        }
    }
    state.storage.set_sidebar_order(order.clone()).map_err(|e| {
        let msg = match e {
            super::super::state::StorageError::NotFound(m)
            | super::super::state::StorageError::Invalid(m)
            | super::super::state::StorageError::Internal(m) => m,
        };
        ApiError::new(axum::http::StatusCode::INTERNAL_SERVER_ERROR, msg)
    })?;
    Ok(Json(json!({ "ok": true, "order": order })))
}

/// `GET /api/sidebar/pins` → `{pins: ["bot:<id>", ...]}`, in pin
/// order — the pinned bots float to the top of the sidebar's one
/// list. Empty when nothing is pinned.
pub async fn sidebar_pins(State(state): State<AppState>) -> Json<Value> {
    Json(json!({ "pins": state.storage.sidebar_pins() }))
}

/// `PUT /api/sidebar/pins` `{pins: [...]}` → `{ok: true, pins}`.
/// Only `bot:` entries with a non-empty id are kept (pinning is a
/// bot affordance); duplicates are removed, first occurrence wins,
/// and the list is capped at 500 like the sidebar order.
pub async fn set_sidebar_pins(
    State(state): State<AppState>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    let raw = body
        .get("pins")
        .and_then(Value::as_array)
        .ok_or_else(|| ApiError::bad_request("pins must be an array"))?;
    let mut pins: Vec<String> = Vec::new();
    for item in raw {
        let Some(entry) = item.as_str() else { continue };
        let valid = entry.starts_with("bot:") && entry.len() > 4;
        if valid && !pins.contains(&entry.to_string()) {
            pins.push(entry.to_string());
        }
        if pins.len() >= 500 {
            break;
        }
    }
    state.storage.set_sidebar_pins(pins.clone()).map_err(|e| {
        let msg = match e {
            super::super::state::StorageError::NotFound(m)
            | super::super::state::StorageError::Invalid(m)
            | super::super::state::StorageError::Internal(m) => m,
        };
        ApiError::new(axum::http::StatusCode::INTERNAL_SERVER_ERROR, msg)
    })?;
    Ok(Json(json!({ "ok": true, "pins": pins })))
}

// ---------------------------------------------------------------------------
// Attention economy settings (IDEA 3) — kv `settings.attention_economy`
// ---------------------------------------------------------------------------

/// The shared GET/PUT response shape: the stored config (or the
/// pinned defaults) PLUS the computed EFFECTIVE ceiling per known
/// channel — the owner sees the numbers that will actually bind
/// deliveries, not just the raw config (DESIGN §2.E).
fn attention_payload(state: &AppState) -> Value {
    let (config, _bad) = crate::server::attention::config_from_raw(
        state.storage.attention_config_raw().as_deref(),
    );
    let effective: Vec<Value> = crate::server::attention::KNOWN_ATTENTION_CHANNELS
        .iter()
        .map(|channel| {
            let capability_max = crate::server::channel_runner::resolve_capabilities(state, channel)
                .and_then(|c| c.max_text_len);
            json!({
                "channel": channel,
                "capability_max": capability_max,
                "configured_cap": config.configured_cap(channel),
                "effective_ceiling": crate::server::attention::effective_ceiling(
                    &config,
                    channel,
                    capability_max,
                ),
            })
        })
        .collect();
    json!({
        "ok": true,
        "config": serde_json::to_value(&config).unwrap_or(Value::Null),
        "effective": effective,
    })
}

/// `GET /api/settings/attention` → `{ok: true, config, effective}`.
pub async fn get_attention_settings(State(state): State<AppState>) -> Json<Value> {
    Json(attention_payload(&state))
}

/// `PUT /api/settings/attention` — body `{enabled?, max_chars?,
/// channels?}` REPLACES the config (absent fields take the pinned
/// defaults). Validated per DESIGN §4: `max_chars` and each
/// override ∈ [100, 8000]; unknown channel ids are rejected with
/// 400 and the stored config is left untouched. Responds with
/// the GET shape.
pub async fn put_attention_settings(
    State(state): State<AppState>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    let config: crate::server::attention::AttentionConfig =
        serde_json::from_value(Value::Object(body))
            .map_err(|e| ApiError::bad_request(format!("invalid attention config: {e}")))?;
    crate::server::attention::validate_config(&config).map_err(ApiError::bad_request)?;
    let raw = serde_json::to_string(&config)
        .map_err(|e| ApiError::bad_request(format!("invalid attention config: {e}")))?;
    state
        .storage
        .set_attention_config_raw(Some(&raw))
        .map_err(|e| {
            let msg = match e {
                super::super::state::StorageError::NotFound(m)
                | super::super::state::StorageError::Invalid(m)
                | super::super::state::StorageError::Internal(m) => m,
            };
            ApiError::new(axum::http::StatusCode::INTERNAL_SERVER_ERROR, msg)
        })?;
    Ok(Json(attention_payload(&state)))
}

// ---------------------------------------------------------------------------
// Initiative-lite settings — kv `settings.initiative`
// ---------------------------------------------------------------------------

fn initiative_payload(state: &AppState) -> Value {
    let (config, _bad) = crate::server::initiative::config_from_raw(
        state.storage.initiative_config_raw().as_deref(),
    );
    json!({
        "ok": true,
        "config": serde_json::to_value(&config).unwrap_or(Value::Null),
    })
}

/// `GET /api/settings/initiative` → `{ok: true, config}` — the
/// global default for proactive suggestions (OFF until the owner
/// opts in; per-bot overrides live on the bot record).
pub async fn get_initiative_settings(State(state): State<AppState>) -> Json<Value> {
    Json(initiative_payload(&state))
}

/// `PUT /api/settings/initiative` — body `{enabled}` REPLACES the
/// config. Responds with the GET shape.
pub async fn put_initiative_settings(
    State(state): State<AppState>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    let config: crate::server::initiative::InitiativeConfig =
        serde_json::from_value(Value::Object(body))
            .map_err(|e| ApiError::bad_request(format!("invalid initiative config: {e}")))?;
    let raw = serde_json::to_string(&config)
        .map_err(|e| ApiError::bad_request(format!("invalid initiative config: {e}")))?;
    state
        .storage
        .set_initiative_config_raw(Some(&raw))
        .map_err(|e| {
            let msg = match e {
                super::super::state::StorageError::NotFound(m)
                | super::super::state::StorageError::Invalid(m)
                | super::super::state::StorageError::Internal(m) => m,
            };
            ApiError::new(axum::http::StatusCode::INTERNAL_SERVER_ERROR, msg)
        })?;
    Ok(Json(initiative_payload(&state)))
}

// ---------------------------------------------------------------------------
// Proactive Messages settings — kv `settings.proactive`
// ---------------------------------------------------------------------------

fn proactive_payload(state: &AppState) -> Value {
    let (config, _bad) = crate::server::proactive::config_from_raw(
        state.storage.proactive_config_raw().as_deref(),
    );
    json!({
        "ok": true,
        "config": serde_json::to_value(&config).unwrap_or(Value::Null),
    })
}

/// `GET /api/settings/proactive` → `{ok: true, config}` — the
/// global default (OFF until the owner opts in) and the per-bot
/// daily cap for proactive messages.
pub async fn get_proactive_settings(State(state): State<AppState>) -> Json<Value> {
    Json(proactive_payload(&state))
}

/// `PUT /api/settings/proactive` — body `{enabled, daily_cap}`
/// REPLACES the config; `daily_cap` is clamped to 1..=50.
/// Responds with the GET shape.
pub async fn put_proactive_settings(
    State(state): State<AppState>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    let mut config: crate::server::proactive::ProactiveConfig =
        serde_json::from_value(Value::Object(body))
            .map_err(|e| ApiError::bad_request(format!("invalid proactive config: {e}")))?;
    config.daily_cap = config.daily_cap.clamp(1, 50);
    let raw = serde_json::to_string(&config)
        .map_err(|e| ApiError::bad_request(format!("invalid proactive config: {e}")))?;
    state
        .storage
        .set_proactive_config_raw(Some(&raw))
        .map_err(|e| {
            let msg = match e {
                super::super::state::StorageError::NotFound(m)
                | super::super::state::StorageError::Invalid(m)
                | super::super::state::StorageError::Internal(m) => m,
            };
            ApiError::new(axum::http::StatusCode::INTERNAL_SERVER_ERROR, msg)
        })?;
    Ok(Json(proactive_payload(&state)))
}

#[cfg(test)]
mod tests {
    use crate::server::channels::FileChannelRegistry;
    use crate::server::defaults::{
        EmptyToolRegistry, GithubUpdater, MemoryStorage, NoHarness,
        StaticProviderRegistry,
    };
    use crate::server::state::{AppState, NewBot, TurnError, TurnRequest, TurnResult};
    use crate::server::{BoxFuture, Harness};
    use super::*;
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};
    use std::time::Instant;

    /// Live end-to-end (network; ignored by default): fetch the REAL
    /// DiasMarketplace skills.json, take its first pack entry, run it
    /// through the existing pipeline (stage+scan → approve), and
    /// confirm the skills land in the installed list.
    #[tokio::test]
    #[ignore = "live network test"]
    async fn skill_marketplace_live_install_end_to_end() {
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("DIAS_HOME", dir.path());
        let raw = reqwest::Client::new()
            .get("https://raw.githubusercontent.com/TheOwlOps/DiasMarketplace/main/skills.json")
            .send()
            .await
            .expect("fetch skills.json")
            .text()
            .await
            .expect("read skills.json");
        let entries = parse_skill_marketplace(&raw);
        assert!(!entries.is_empty(), "real skills.json must yield entries");
        let pack = entries
            .iter()
            .find(|e| e.kind == "pack")
            .expect("a pack entry exists");
        let report = crate::tools::skills::stage_skill_pack(&pack.source)
            .expect("stage the pack through the existing pipeline");
        assert!(!report.staged.is_empty(), "pack staged zero skills");
        for meta in &report.staged {
            assert_ne!(meta.scan_verdict, "dangerous");
            crate::tools::skills::approve_staged_skill(&meta.name)
                .unwrap_or_else(|e| panic!("approve {}: {e:?}", meta.name));
        }
        let installed = crate::tools::skills::list_installed_skills();
        for meta in &report.staged {
            assert!(
                installed.iter().any(|s| s.name == meta.name),
                "staged skill {} not installed after approve",
                meta.name
            );
        }
    }

    #[test]
    fn skill_marketplace_parser_keeps_only_valid_entries() {
        let raw = r#"{"skills":[
            {"name":"good-one","publisher":"P","description":"d","license":"MIT","category":"docs","source":"https://github.com/x/y","kind":"pack"},
            {"name":"bad name!","source":"https://github.com/x/y","kind":"skill"},
            {"name":"no-https","source":"git@github.com:x/y.git","kind":"skill"},
            {"name":"bad-kind","source":"https://github.com/x/y","kind":"widget"}
        ]}"#;
        let out = parse_skill_marketplace(raw);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].name, "good-one");
        assert_eq!(out[0].kind, "pack");
        assert!(parse_skill_marketplace("not json").is_empty());
        assert!(parse_skill_marketplace("{}").is_empty());
    }

    fn state_with_channels_at(dir: &std::path::Path) -> AppState {
        let mut state = AppState::with_defaults_at_skills_dir(None);
        state.channels = Arc::new(FileChannelRegistry::with_base_dir(dir.to_path_buf()));
        state
    }

    /// Seed `$DIAS_HOME/channels.json` the way a successful
    /// `POST /api/channels/telegram/connect` would (live verify skipped —
    /// this tests the status mapping, not the Telegram API).
    fn seed_telegram_connected(dir: &std::path::Path) {
        let doc = serde_json::json!({
            "channels": {
                "telegram": {
                    "token": "123456:TESTTOKEN",
                    "bot_username": "testbot",
                    "connected_at": "2026-10-17T10:00:00"
                }
            }
        });
        std::fs::write(
            dir.join("channels.json"),
            serde_json::to_string_pretty(&doc).unwrap(),
        )
        .unwrap();
    }

    fn entry<'a>(body: &'a Value, name: &str) -> &'a Value {
        body["channels"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == name)
            .unwrap_or_else(|| panic!("no channel entry for {name}: {body}"))
    }

    #[tokio::test]
    async fn channels_status_reflects_configured_telegram() {
        let dir = tempfile::tempdir().unwrap();
        seed_telegram_connected(dir.path());
        let state = state_with_channels_at(dir.path());
        let Json(body) = channels_status(State(state)).await;
        let tg = entry(&body, "telegram");
        assert_eq!(tg["connected"], Value::Bool(true));
        // Legacy contract: all 8 known channels present, in order.
        assert_eq!(body["channels"].as_array().unwrap().len(), 8);
    }

    #[tokio::test]
    async fn channels_status_honest_when_nothing_configured() {
        let dir = tempfile::tempdir().unwrap();
        let state = state_with_channels_at(dir.path());
        let Json(body) = channels_status(State(state)).await;
        for c in body["channels"].as_array().unwrap() {
            assert_eq!(c["connected"], Value::Bool(false), "entry: {c}");
            let detail = c["detail"].as_str().unwrap_or("");
            // The old "gateway daemon not wired" placeholder must be gone.
            assert!(
                !detail.contains("not wired"),
                "placeholder detail leaked: {detail}"
            );
            assert!(!detail.is_empty(), "detail must explain why: {c}");
        }
        // Telegram with no credential → not configured (not "unsupported").
        let tg = entry(&body, "telegram");
        assert!(tg["detail"].as_str().unwrap().contains("token")
            || tg["detail"].as_str().unwrap().contains("Token")
            || tg["detail"].as_str().unwrap().contains("kết nối"),
            "unexpected telegram detail: {}", tg["detail"]);
    }

    // -- auto-compact decision -------------------------------------------

    fn msg(id: i64, role: &str, chars: usize) -> crate::server::state::SessionMessage {
        crate::server::state::SessionMessage {
            id,
            role: role.to_string(),
            content: "x".repeat(chars),
            created_at: 0,
        }
    }

    /// `n` alternating user/assistant messages of `chars` chars each,
    /// ids 1..=n.
    fn history_of(n: usize, chars: usize) -> Vec<crate::server::state::SessionMessage> {
        (1..=n as i64)
            .map(|id| msg(id, if id % 2 == 1 { "user" } else { "assistant" }, chars))
            .collect()
    }

    #[test]
    fn auto_compact_estimate_is_total_chars_over_four() {
        let history = vec![msg(1, "user", 100), msg(2, "assistant", 300)];
        assert_eq!(estimate_history_tokens(&history), 100);
        assert_eq!(estimate_history_tokens(&[]), 0);
    }

    #[test]
    fn auto_compact_not_due_for_light_history() {
        // 30 turn messages but only ~750 estimated tokens.
        assert!(!auto_compact_due(&history_of(30, 100), None));
        // Message count alone never triggers: 80 short messages
        // (~2k tokens) stay under the token budget.
        assert!(!auto_compact_due(&history_of(80, 100), None));
    }

    #[test]
    fn auto_compact_due_above_token_threshold() {
        // 12 turn messages × 9000 chars = 27k estimated tokens > 24k.
        assert!(auto_compact_due(&history_of(12, 9000), None));
    }

    #[test]
    fn auto_compact_threshold_must_be_exceeded_not_met() {
        // Exactly 24_000 estimated tokens (96_000 chars): NOT due.
        let mut history = history_of(12, 8000);
        assert_eq!(estimate_history_tokens(&history), AUTO_COMPACT_TOKEN_THRESHOLD);
        assert!(!auto_compact_due(&history, None));
        // One more token tips it over.
        history.last_mut().unwrap().content.push_str("xxxx");
        assert!(auto_compact_due(&history, None));
    }

    #[test]
    fn auto_compact_requires_min_turns() {
        // Huge but only 4 turn messages: the manual route's floor applies.
        let history = vec![
            msg(1, "user", 40_000),
            msg(2, "assistant", 40_000),
            msg(3, "user", 40_000),
            msg(4, "assistant", 40_000),
        ];
        assert!(!auto_compact_due(&history, None));
        // System messages do not count toward the floor either.
        let mut history = history_of(6, 100);
        for id in 7..=26 {
            history.push(msg(id, "system", 9000));
        }
        assert!(!auto_compact_due(&history, None));
    }

    // -- post-compact memory extraction -------------------------------

    fn test_state(harness: Arc<dyn Harness>) -> AppState {
        AppState {
            harness,
            tools: Arc::new(EmptyToolRegistry),
            providers: Arc::new(StaticProviderRegistry::default()),
            storage: Arc::new(MemoryStorage::new()),
            updater: Arc::new(GithubUpdater::new("test")),
            channels: Arc::new(FileChannelRegistry::new()),
            channel_adapters: Arc::new(crate::server::channels::adapter::AdapterRegistry::default()),
            version: "test".to_string(),
            start: Instant::now(),
            skills_dir: None,
            log: Arc::new(Mutex::new(VecDeque::new())),
            turn: Arc::new(crate::server::state::TurnLocks::new()),
            pool: Arc::new(crate::server::state::TurnPool::new()),
            daemon_wired: false,
            api_port: 18080,
            instance_id: "test-instance-id".to_string(),
            mcp: dias_mcp::McpManager::new(),
            tickets: Arc::new(crate::server::tickets::TicketStore::in_memory()),
        }
    }

    fn new_bot(name: &str) -> NewBot {
        NewBot {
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
        }
    }

    #[test]
    fn extraction_prompt_is_strict_and_carries_the_summary() {
        let p = build_memory_extraction_prompt("User decided to ship the beta on Friday.");
        assert!(p.contains("User decided to ship the beta on Friday."));
        assert!(p.contains("ONLY a JSON array of strings"));
        assert!(p.contains("At most 5 facts"));
        assert!(p.contains("user preferences"));
    }

    #[test]
    fn parse_extracted_facts_accepts_bare_fenced_and_wrapped_arrays() {
        let bare = r#"["User prefers tea", "Project codename is Falcon"]"#;
        assert_eq!(parse_extracted_facts(bare).len(), 2);
        let fenced = "```json\n[\"User prefers tea\"]\n```";
        assert_eq!(
            parse_extracted_facts(fenced),
            vec!["User prefers tea".to_string()]
        );
        let wrapped = "Here are the facts: [\"User prefers tea\"] — done.";
        assert_eq!(parse_extracted_facts(wrapped).len(), 1);
        assert_eq!(parse_extracted_facts("[]"), Vec::<String>::new());
    }

    #[test]
    fn parse_extracted_facts_rejects_junk() {
        assert!(parse_extracted_facts("").is_empty());
        assert!(parse_extracted_facts("no facts here").is_empty());
        assert!(parse_extracted_facts("[not json]").is_empty());
        // A lone object is not an array — no partial credit.
        assert!(parse_extracted_facts(r#"{"fact": "single object"}"#).is_empty());
        // Numbers and other non-string scalars never become facts.
        assert!(parse_extracted_facts("[1, 2, 3]").is_empty());
        assert!(parse_extracted_facts("[true, null]").is_empty());
    }

    #[test]
    fn parse_extracted_facts_accepts_object_entries_and_sanitizes() {
        let raw = r#"[{"fact": "  User   prefers   tea "}, {"text": "Project is Dias"}, {"other": 1}, "", "ab", 42]"#;
        assert_eq!(
            parse_extracted_facts(raw),
            vec![
                "User prefers tea".to_string(),
                "Project is Dias".to_string()
            ]
        );
        // Overlong entries are dropped whole, never truncated.
        let long = format!("[\"{}\"]", "x".repeat(600));
        assert!(parse_extracted_facts(&long).is_empty());
    }

    #[test]
    fn bot_id_for_session_matches_botmsg_conventions() {
        let state = test_state(Arc::new(NoHarness));
        let bot = state.storage.create_bot(new_bot("Resolver")).unwrap();
        let id = bot.id.as_str();
        // 1:1 bot chat.
        assert_eq!(
            bot_id_for_session(&state, &format!("botmsg_{id}")).as_deref(),
            Some(id)
        );
        // Direct bot-to-bot DM session.
        assert_eq!(
            bot_id_for_session(&state, &format!("botmsg_dm_{id}")).as_deref(),
            Some(id)
        );
        // Group-context DM session: botmsg_<group>_<bot>.
        assert_eq!(
            bot_id_for_session(&state, &format!("botmsg_bgroup_1_2_{id}")).as_deref(),
            Some(id)
        );
        // Unknown bot, unbound channel, and plain chat sessions: no owner.
        assert_eq!(bot_id_for_session(&state, "botmsg_bot_nope"), None);
        assert_eq!(bot_id_for_session(&state, "chan_telegram_42"), None);
        assert_eq!(bot_id_for_session(&state, "plain-session"), None);
        // Scoped /api/chat session: botchat_<bot_id>_<client_id>.
        assert_eq!(
            bot_id_for_session(&state, &format!("botchat_{id}_client-1")).as_deref(),
            Some(id)
        );
        assert_eq!(bot_id_for_session(&state, "botchat_bot_nope_client-1"), None);
    }

    #[tokio::test]
    async fn extraction_skips_cleanly_without_llm() {
        // NoHarness reports is_configured() == false: the extractor
        // must return 0 without running a turn or touching memory.
        let state = test_state(Arc::new(NoHarness));
        let bot = state.storage.create_bot(new_bot("Skip")).unwrap();
        let n = extract_memory_facts_after_compact(
            &state,
            &format!("botmsg_{}", bot.id),
            "User decided many durable things.",
        )
        .await;
        assert_eq!(n, 0);
    }

    /// Scripted harness for the compact → extract pipeline: the
    /// summarizer session (`compact_<id>`) answers with a summary,
    /// the extractor session (`memextract_<id>`) answers with a
    /// dup-heavy JSON fact list.
    struct CompactExtractHarness;

    impl Harness for CompactExtractHarness {
        fn is_configured(&self) -> bool {
            true
        }

        fn run_turn(&self, req: TurnRequest) -> BoxFuture<'_, Result<TurnResult, TurnError>> {
            let reply = if req.session_id.starts_with("memextract_") {
                "[\"User prefers black coffee without sugar\", \
                  \"User's main project is called Dias\", \
                  \"User prefers black coffee without sugar\"]"
                    .to_string()
            } else if req.session_id.starts_with("compact_") {
                "The user drinks black coffee without sugar and is building \
                 a project called Dias."
                    .to_string()
            } else {
                "ok".to_string()
            };
            Box::pin(async move {
                Ok(TurnResult {
                    reply,
                    strategy: "direct".to_string(),
                    errors: serde_json::Map::new(),
                })
            })
        }
    }

    #[tokio::test]
    async fn compact_route_promotes_extracted_facts_to_bot_memory() {
        // Memory writes land in $DIAS_HOME/bot_memory.json — point
        // DIAS_HOME at a temp dir and restore it before asserting
        // (same pattern as the attachments tests in bot_groups_tests).
        let dir = tempfile::tempdir().unwrap();
        let prev = std::env::var("DIAS_HOME").ok();
        unsafe { std::env::set_var("DIAS_HOME", dir.path()) };

        let state = test_state(Arc::new(CompactExtractHarness));
        let bot = state.storage.create_bot(new_bot("Extract")).unwrap();
        let session_id = format!("botmsg_{}", bot.id);
        for i in 0..12 {
            let role = if i % 2 == 0 { "user" } else { "assistant" };
            state.storage.append_session_message(
                &session_id,
                role,
                "We talked about coffee and the Dias project roadmap.",
            );
        }
        let Json(body) = compact_session(State(state), Path(session_id))
            .await
            .unwrap();
        let facts = crate::tools::memory::facts_for(&bot.id);

        match prev {
            Some(v) => unsafe { std::env::set_var("DIAS_HOME", v) },
            None => unsafe { std::env::remove_var("DIAS_HOME") },
        }

        assert_eq!(body["ok"], json!(true), "body: {body}");
        assert!(body["summary"]
            .as_str()
            .unwrap()
            .contains("black coffee"));
        // The extractor returned the same fact twice — dedupe keeps 2.
        assert_eq!(body["extracted_facts"], json!(2), "body: {body}");
        assert_eq!(facts.len(), 2, "facts: {facts:?}");
        assert!(facts
            .iter()
            .any(|f| f.text == "User prefers black coffee without sugar"));
        assert!(facts
            .iter()
            .any(|f| f.text == "User's main project is called Dias"));
    }

    #[test]
    fn auto_compact_watermark_blocks_recompaction_until_regrowth() {
        let history = history_of(12, 9000);
        // Watermark covers the newest message: nothing beyond it.
        assert!(!auto_compact_due(&history, Some(12)));
        // Only 4 messages beyond the watermark: not enough regrowth.
        assert!(!auto_compact_due(&history, Some(8)));

        // A long history that kept growing past a compaction: due again
        // only once >= AUTO_COMPACT_MIN_NEW_MESSAGES messages are new.
        let history = history_of(30, 4000); // 30k estimated tokens
        assert!(auto_compact_due(&history, Some(15))); // 15 beyond
        assert!(!auto_compact_due(&history, Some(21))); // 9 beyond
        assert!(auto_compact_due(&history, Some(20))); // exactly 10 beyond
    }

    // -----------------------------------------------------------------
    // GET /api/sessions/{id}/last-turn
    // -----------------------------------------------------------------

    /// RAII guard pointing `$DIAS_HOME` at a fresh temp dir (the
    /// digest store lives under it) — same pattern as the browser
    /// route tests.
    static DIGEST_HOME_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    struct DigestTempHome {
        _dir: tempfile::TempDir,
        prev: Option<String>,
        _guard: std::sync::MutexGuard<'static, ()>,
    }

    fn digest_temp_home() -> DigestTempHome {
        let guard = DIGEST_HOME_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let prev = std::env::var("DIAS_HOME").ok();
        std::env::set_var("DIAS_HOME", dir.path());
        DigestTempHome {
            _dir: dir,
            prev,
            _guard: guard,
        }
    }

    impl Drop for DigestTempHome {
        fn drop(&mut self) {
            match &self.prev {
                Some(v) => std::env::set_var("DIAS_HOME", v),
                None => std::env::remove_var("DIAS_HOME"),
            }
        }
    }

    #[tokio::test]
    async fn last_turn_route_returns_recorded_digest_and_null_for_unknown() {
        use axum::body::{to_bytes, Body};
        use axum::http::{Request, StatusCode};
        use tower::ServiceExt;

        let _home = digest_temp_home();

        // Record a digest the way the wiring layer does: computed
        // from a real trajectory, then persisted per session.
        let mut traj = crate::harness::trajectory::Trajectory::new("sess-route");
        traj.record_step(
            "read",
            Some("file_read".into()),
            Some(serde_json::json!({"path": "/tmp/x.txt"})),
            Some("ok".into()),
        );
        let digest = traj.digest(None, true, "ok");
        crate::server::digests::record_turn_digest(&digest);

        let router = crate::server::router_with_token(
            AppState::with_defaults(),
            "misc-last-turn-test-token".to_string(),
        );
        let call = |uri: &str| {
            let router = router.clone();
            let uri = uri.to_string();
            async move {
                let req = Request::builder()
                    .method("GET")
                    .uri(uri)
                    .header("authorization", "Bearer misc-last-turn-test-token")
                    .body(Body::empty())
                    .unwrap();
                let res = router.oneshot(req).await.unwrap();
                let status = res.status();
                let bytes = to_bytes(res.into_body(), usize::MAX).await.unwrap();
                (status, serde_json::from_slice::<Value>(&bytes).unwrap())
            }
        };

        let (status, v) = call("/api/sessions/sess-route/last-turn").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(v["ok"], json!(true));
        assert_eq!(v["session_id"], json!("sess-route"));
        assert_eq!(v["digest"]["session_id"], json!("sess-route"));
        assert_eq!(v["digest"]["success"], json!(true));
        assert_eq!(v["digest"]["files_touched"], json!(["/tmp/x.txt"]));
        assert_eq!(
            v["digest"]["tools_used"],
            json!([{ "name": "file_read", "count": 1 }])
        );

        let (status, v) = call("/api/sessions/never-seen/last-turn").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(v["digest"], Value::Null);
    }

    // -- session messages pagination ----------------------------------

    fn seed_messages(state: &AppState, session_id: &str, n: usize) -> Vec<i64> {
        for i in 0..n {
            let role = if i % 2 == 0 { "user" } else { "assistant" };
            state
                .storage
                .append_session_message(session_id, role, &format!("message {i}"));
        }
        state
            .storage
            .list_session_messages(session_id)
            .iter()
            .map(|m| m.id)
            .collect()
    }

    fn page_query(
        limit: Option<&str>,
        offset: Option<&str>,
        before: Option<&str>,
    ) -> SessionMessagesQuery {
        SessionMessagesQuery {
            limit: limit.map(str::to_string),
            offset: offset.map(str::to_string),
            before: before.map(str::to_string),
        }
    }

    async fn fetch_messages(state: &AppState, session_id: &str, q: SessionMessagesQuery) -> Value {
        let Json(body) = session_messages(
            State(state.clone()),
            Path(session_id.to_string()),
            Query(q),
        )
        .await;
        body
    }

    fn ids_of(body: &Value) -> Vec<i64> {
        body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["id"].as_i64().unwrap())
            .collect()
    }

    #[tokio::test]
    async fn session_messages_default_response_is_unchanged() {
        let state = test_state(Arc::new(NoHarness));
        let ids = seed_messages(&state, "sess-page-default", 5);
        let body = fetch_messages(&state, "sess-page-default", SessionMessagesQuery::default())
            .await;
        // Parity with the pre-pagination envelope, value for value:
        // the full list, oldest first, count = full length.
        let stored = state.storage.list_session_messages("sess-page-default");
        assert_eq!(body, json!({ "messages": stored, "count": stored.len() }));
        assert_eq!(ids_of(&body), ids);
        assert_eq!(body["count"], json!(5));
    }

    #[tokio::test]
    async fn session_messages_limit_caps_the_page() {
        let state = test_state(Arc::new(NoHarness));
        let ids = seed_messages(&state, "sess-page-limit", 5);
        let body = fetch_messages(
            &state,
            "sess-page-limit",
            page_query(Some("2"), None, None),
        )
        .await;
        assert_eq!(ids_of(&body), ids[..2].to_vec());
        // In a parameterized response, count = messages returned.
        assert_eq!(body["count"], json!(2));
    }

    #[tokio::test]
    async fn session_messages_offset_and_limit_window() {
        let state = test_state(Arc::new(NoHarness));
        let ids = seed_messages(&state, "sess-page-window", 5);
        let body = fetch_messages(
            &state,
            "sess-page-window",
            page_query(Some("2"), Some("1"), None),
        )
        .await;
        assert_eq!(ids_of(&body), ids[1..3].to_vec());
        assert_eq!(body["count"], json!(2));
    }

    #[tokio::test]
    async fn session_messages_before_excludes_newer_and_equal() {
        let state = test_state(Arc::new(NoHarness));
        let ids = seed_messages(&state, "sess-page-before", 5);
        let cursor = ids[3].to_string();
        let body = fetch_messages(
            &state,
            "sess-page-before",
            page_query(None, None, Some(&cursor)),
        )
        .await;
        // Strictly older than the cursor: the cursor message itself
        // and everything newer are excluded.
        assert_eq!(ids_of(&body), ids[..3].to_vec());
        assert_eq!(body["count"], json!(3));
    }

    #[tokio::test]
    async fn session_messages_combined_before_offset_limit() {
        let state = test_state(Arc::new(NoHarness));
        let ids = seed_messages(&state, "sess-page-combo", 6);
        let cursor = ids[4].to_string();
        let body = fetch_messages(
            &state,
            "sess-page-combo",
            page_query(Some("1"), Some("1"), Some(&cursor)),
        )
        .await;
        // before → ids[0..4], offset skips ids[0], limit keeps one.
        assert_eq!(ids_of(&body), vec![ids[1]]);
        assert_eq!(body["count"], json!(1));
    }

    #[tokio::test]
    async fn session_messages_invalid_params_fall_back_to_unbounded() {
        let state = test_state(Arc::new(NoHarness));
        let ids = seed_messages(&state, "sess-page-invalid", 4);
        let body = fetch_messages(
            &state,
            "sess-page-invalid",
            page_query(Some("abc"), Some("xyz"), Some("nope")),
        )
        .await;
        assert_eq!(ids_of(&body), ids);
        assert_eq!(body["count"], json!(4));
    }
}
