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
//! The search space depends on WHO is asking; the rules are the
//! shared ones in [`super::session_scope`] (identity only from the
//! turn context, never from a tool argument): no bot context → the
//! legacy global search; a bot turn searches only its own sessions,
//! and on bot-requested surfaces (DM recipient, group, routine,
//! subagent) its owner-private sessions are excluded too. An empty
//! computed scope returns no hits — it never falls back to the
//! global search.

use async_trait::async_trait;
use serde_json::{json, Value};

use super::session_scope::{
    context_bot_id, context_dm_depth, context_session_id, cron_session_ids_for_bot,
    is_owner_direct, scoped_session_ids,
};
use super::{opt_u64, req_str, schema_of, Tool, ToolError};
use crate::server::state::boom_home_dir;
use crate::storage::Storage;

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
        // Whether this search ran inside a bot's scope (and, on a
        // bot-requested surface, without its owner-private sessions):
        // an empty scoped result must say so, or "nothing found"
        // reads as "it never happened" when the conversation simply
        // sits outside this bot's scope.
        let mut scope_note: Option<String> = None;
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
                // The bot's own routine sessions, resolved from
                // the cron store (the session id alone cannot
                // prove ownership).
                let own_cron_sessions = cron_session_ids_for_bot(&bot_id);
                let allowed = scoped_session_ids(
                    &bot_id,
                    &group_ids,
                    &all_session_ids,
                    &own_cron_sessions,
                    current.as_deref(),
                    owner_direct,
                );
                let found = sessions
                    .search_messages_scoped(&query, limit, &allowed)
                    .map_err(|e| ToolError::Other(format!("session search failed: {e}")))?;
                if found.is_empty() {
                    scope_note = Some(if owner_direct {
                        "No matches in YOUR OWN conversations. This search only covers \
                         this bot's own sessions — never another bot's chats and never \
                         the owner's chats elsewhere — so a conversation held with a \
                         different bot will not appear here. Try the conversation's own \
                         wording, or ask the owner to check with that bot."
                            .to_string()
                    } else {
                        "No matches in the conversations open to you on this surface. \
                         On a bot-requested turn (a DM from another bot, a group, a \
                         routine) your owner-private 1:1 history is out of scope and \
                         other bots' chats are never searched — an empty result here \
                         does not mean the conversation never happened. Work from the \
                         context you were given, or ask the requesting bot / the owner \
                         for the detail instead of searching wider."
                            .to_string()
                    });
                }
                found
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
        let mut out = json!({
            "ok": true,
            "query": query,
            "count": hits.len(),
            "hits": hits,
        });
        if let Some(note) = scope_note {
            out["note"] = json!(note);
        }
        Ok(out)
    }
}

#[cfg(test)]
#[path = "session_search_tests.rs"]
mod tests;
