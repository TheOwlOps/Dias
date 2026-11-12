//! `session_search`: full-text search across ALL past conversations.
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
//! Scope, honestly: only the 1:1 chat `messages` table is indexed
//! (bot-group transcripts live in their own tables), and the tool is
//! context-free like every other builtin — it receives no session id,
//! so hits from the conversation currently in progress are not
//! filtered out.

use async_trait::async_trait;
use serde_json::{json, Value};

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
        "Search the TEXT of all past conversation messages (every chat session, not just the \
         current one) and return ranked excerpts with the session id, role and timestamp of \
         each match. Use when the user refers to something discussed before — 'last time we \
         talked about…', 'what did I say about…' — or to recover decisions, numbers and names \
         from earlier conversations instead of asking the user to repeat them. Search with \
         the conversation's own wording, in whatever language it used (Vietnamese, Chinese, \
         English…): diacritics are significant, and search terms need at least 3 characters. \
         For the user's ingested documents use `search_knowledge`; for distilled long-term \
         facts use `recall_facts`."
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
        let hits = storage
            .sessions()
            .search_messages(&query, limit)
            .map_err(|e| ToolError::Other(format!("session search failed: {e}")))?;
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
