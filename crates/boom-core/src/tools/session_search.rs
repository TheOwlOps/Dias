//! `session_search`: full-text search across past conversations.
//!
//! Chat turns only ever replay the tail of the current session, so
//! anything said in an older conversation is invisible to the model
//! unless it was distilled into a long-term fact. This tool closes
//! that gap: it searches the persisted message store (the same
//! `messages` table every chat writes to) through the `messages_fts`
//! FTS5 index — trigram tokenizer, so spaceless CJK text matches
//! mid-sentence and Vietnamese diacritics stay significant, exactly
//! like the knowledge base search.
//!
//! # Scoping (per-bot isolation)
//!
//! The search space depends on WHO is asking, and identity comes
//! only from the turn context (`BOT_FACTORY_CONTEXT`,
//! `PLAN_CONTEXT`, `DM_CONTEXT`) — never from a tool argument, so a
//! model cannot widen its own scope:
//!
//! - **No bot context** (the owner's bot-less main chat, direct
//!   owner tool dispatch): the legacy global search over every
//!   session. The owner searching their own data crosses no bot
//!   boundary.
//! - **Bot turn, owner-direct surface** (the bot's own 1:1 session
//!   is the current conversation and no DM chain is active): the
//!   bot's own sessions — its owner 1:1 (`botmsg_<bot>` and its
//!   variants, `botchat_<bot>_…`), its DM session
//!   (`botmsg_dm_<bot>`), and its per-group sessions
//!   (`botmsg_<group>_<bot>` for groups it belongs to).
//! - **Bot turn, bot-requested surface** (DM recipient turn, group
//!   turn, routine fire, subagent run — anything that is not the
//!   owner's direct conversation with this bot): the owner-private
//!   sessions above are EXCLUDED. The bot may search the
//!   conversation it is currently in and its group sessions (shared
//!   history) only. This is the rule that keeps a delegated DM from
//!   becoming a read path into what the owner privately told the
//!   recipient bot (Primary Bot drill 4, 2026-11-16).
//!
//! Other bots' sessions, the bot-less main chat, channel sessions
//! and foreign routine sessions never match a bot's scope: group
//! membership is resolved from the group store and every other
//! pattern is anchored on the caller's exact bot id. An empty
//! computed scope returns no hits — it never falls back to the
//! global search.

use async_trait::async_trait;
use serde_json::{json, Value};

use super::{opt_u64, req_str, schema_of, Tool, ToolError};
use crate::groups::bot_factory::BOT_FACTORY_CONTEXT;
use crate::groups::dm::DM_CONTEXT;
use crate::server::state::boom_home_dir;
use crate::storage::Storage;
use crate::tools::plan::PLAN_CONTEXT;

/// The calling bot's id, from the turn context. `None` outside a
/// bot turn (owner surfaces).
fn context_bot_id() -> Option<String> {
    BOT_FACTORY_CONTEXT
        .try_with(|ctx| ctx.requester_bot_id.clone())
        .ok()
        .filter(|id| !id.is_empty())
}

/// The current turn's session id, from the plan context the wiring
/// layer installs around every harness turn.
fn context_session_id() -> Option<String> {
    PLAN_CONTEXT.try_with(|ctx| ctx.session_id.clone()).ok()
}

/// Depth of the DM chain this turn runs inside, when a DM context
/// is installed. Depth ≥ 1 means this turn was requested by another
/// bot (a DM recipient / chained turn), never by the owner directly.
fn context_dm_depth() -> Option<u8> {
    DM_CONTEXT.try_with(|ctx| ctx.depth).ok()
}

/// Is this turn the owner's direct conversation with bot `bot_id`?
/// True only when the current session is the bot's own 1:1
/// namespace (`botmsg_<bot>` / a `botmsg_<bot>_…` variant /
/// `botchat_<bot>_…`) and no DM chain is active. Everything else —
/// DM recipient turns, group turns, routine fires, subagent runs,
/// unknown session shapes — is bot-requested and fails closed.
fn is_owner_direct(bot_id: &str, current_session: Option<&str>, dm_depth: Option<u8>) -> bool {
    if dm_depth.unwrap_or(0) >= 1 {
        return false;
    }
    let Some(session) = current_session else {
        return false;
    };
    session == format!("botmsg_{bot_id}")
        || session.starts_with(&format!("botmsg_{bot_id}_"))
        || session.starts_with(&format!("botchat_{bot_id}_"))
}

/// Compute the session ids a bot may search, from its id and the
/// store's facts. Pure (all inputs injected) so the scoping rules
/// are unit-testable without a server.
///
/// - `group_ids`: every group the bot belongs to (store-resolved).
/// - `all_session_ids`: every session id in the store (used only to
///   enumerate the bot's own `botchat_<bot>_…` / `botmsg_<bot>_…`
///   prefixed namespaces by exact prefix match).
/// - `current_session`: the turn's own session — always searchable
///   (it is the conversation the bot is currently in).
/// - `owner_direct`: whether the owner-private sessions
///   (1:1 + botchat) join the scope; see [`is_owner_direct`].
fn scoped_session_ids(
    bot_id: &str,
    group_ids: &[String],
    all_session_ids: &[String],
    current_session: Option<&str>,
    owner_direct: bool,
) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut push = |id: String| {
        if !out.contains(&id) {
            out.push(id);
        }
    };
    // Shared history: the bot's per-group sessions (its side of
    // every group it belongs to, group-DM recipient turns included).
    for gid in group_ids {
        push(format!("botmsg_{gid}_{bot_id}"));
    }
    if owner_direct {
        // The bot's own DM inbox session (bot-to-bot threads it
        // received) — its own coordination history.
        push(format!("botmsg_dm_{bot_id}"));
        // Owner-private: the canonical 1:1, its variants, and the
        // chat route's per-bot scoped sessions.
        push(format!("botmsg_{bot_id}"));
        let msg_prefix = format!("botmsg_{bot_id}_");
        let chat_prefix = format!("botchat_{bot_id}_");
        for sid in all_session_ids {
            if sid.starts_with(&msg_prefix) || sid.starts_with(&chat_prefix) {
                push(sid.clone());
            }
        }
    }
    if let Some(session) = current_session {
        push(session.to_string());
    }
    out
}

pub struct SessionSearch;

#[async_trait]
impl Tool for SessionSearch {
    fn name(&self) -> &str {
        "session_search"
    }

    fn description(&self) -> &str {
        "Search the TEXT of past conversation messages and return ranked excerpts with the \
         session id, role and timestamp of each match. Use when the user refers to something \
         discussed before — 'last time we talked about…', 'what did I say about…' — or to \
         recover decisions, numbers and names from earlier conversations instead of asking \
         the user to repeat them. Scope: in a bot conversation the search covers ONLY that \
         bot's own conversations (its chats with the owner, its group sessions, its bot \
         DMs) — never another bot's chats and never the owner's chats with anyone else; \
         when another bot has asked you something, the owner's private 1:1 history with you \
         is out of scope as well. Search with the conversation's own wording, in whatever \
         language it used (Vietnamese, Chinese, English…): diacritics are significant, and \
         search terms need at least 3 characters. For the user's ingested documents use \
         `search_knowledge`; for distilled long-term facts use `recall_facts`."
    }

    fn schema(&self) -> Value {
        schema_of(
            &[
                (
                    "query",
                    "string",
                    "Keywords to search for in past conversation messages, in the conversations' own wording",
                ),
                ("limit", "integer", "Max matches to return (default 10)"),
            ],
            &["query"],
        )
    }

    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let query = req_str(&args, "query")?;
        let limit = opt_u64(&args, "limit", 10).clamp(1, 50) as usize;
        let db_path = boom_home_dir().join("boom.db");
        if !db_path.exists() {
            // No chat database yet — an empty result, not an error
            // (same contract as the knowledge base on a fresh home).
            return Ok(json!({"ok": true, "query": query, "hits": [], "count": 0}));
        }
        // Storage::open applies the schema (FTS table + sync triggers)
        // and the one-time backfill, so the index is guaranteed to
        // exist and be current even for databases written by older
        // builds.
        let storage = Storage::open(&db_path)
            .map_err(|e| ToolError::Other(format!("session db open failed: {e}")))?;
        let sessions = storage.sessions();
        let hits = match context_bot_id() {
            // Owner surface (no bot identity in this turn): the
            // legacy global search — the owner reads their own data.
            None => sessions
                .search_messages(&query, limit)
                .map_err(|e| ToolError::Other(format!("session search failed: {e}")))?,
            Some(bot_id) => {
                let current = context_session_id();
                let owner_direct = is_owner_direct(
                    &bot_id,
                    current.as_deref(),
                    context_dm_depth(),
                );
                // Group membership from the store (never guessed
                // from session-id shapes).
                let group_ids: Vec<String> = storage
                    .bot_groups()
                    .list()
                    .map(|groups| {
                        groups
                            .into_iter()
                            .filter(|g| g.bot_ids.iter().any(|id| id == &bot_id))
                            .map(|g| g.id)
                            .collect()
                    })
                    .unwrap_or_default();
                let all_session_ids: Vec<String> = sessions
                    .list_sessions()
                    .map(|list| list.into_iter().map(|s| s.id).collect())
                    .unwrap_or_default();
                let allowed = scoped_session_ids(
                    &bot_id,
                    &group_ids,
                    &all_session_ids,
                    current.as_deref(),
                    owner_direct,
                );
                sessions
                    .search_messages_scoped(&query, limit, &allowed)
                    .map_err(|e| ToolError::Other(format!("session search failed: {e}")))?
            }
        };
        let hits: Vec<Value> = hits
            .into_iter()
            .map(|h| {
                json!({
                    "session_id": h.session_id,
                    "role": h.role,
                    "snippet": h.snippet,
                    "created_at": h.created_at,
                })
            })
            .collect();
        Ok(json!({
            "ok": true,
            "query": query,
            "count": hits.len(),
            "hits": hits,
        }))
    }
}

#[cfg(test)]
#[path = "session_search_tests.rs"]
mod tests;
