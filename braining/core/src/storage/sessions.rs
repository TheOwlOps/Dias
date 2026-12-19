//! Chat sessions and their messages.

use super::{now_unix, Result};
use rusqlite::{params, Connection};
use std::sync::Mutex;

/// A chat session (conversation).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    /// Unique session id.
    pub id: String,
    /// Display title.
    pub title: String,
    /// Creation time, Unix epoch seconds.
    pub created_at: i64,
    /// Last activity time, Unix epoch seconds (bumped on new messages).
    pub updated_at: i64,
}

/// A single chat message inside a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    /// Row id, increasing in insertion order.
    pub id: i64,
    pub session_id: String,
    /// e.g. `"user"`, `"assistant"`, `"system"`, `"tool"`.
    pub role: String,
    pub content: String,
    /// Creation time, Unix epoch seconds.
    pub created_at: i64,
}

/// CRUD access to the `sessions` and `messages` tables.
///
/// Borrows the shared [`Mutex<Connection>`] from [`super::Storage`]; the
/// mutex is locked once per method call, so every method is atomic with
/// respect to other threads using the same `Storage`.
pub struct SessionStore<'a> {
    conn: &'a Mutex<Connection>,
}

impl<'a> SessionStore<'a> {
    pub(crate) fn new(conn: &'a Mutex<Connection>) -> Self {
        SessionStore { conn }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Connection> {
        // A poisoned mutex still guards a usable connection; recover instead
        // of panicking so one failed thread cannot take the DB down.
        self.conn.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn session_from_row(row: &rusqlite::Row) -> rusqlite::Result<Session> {
        Ok(Session {
            id: row.get(0)?,
            title: row.get(1)?,
            created_at: row.get(2)?,
            updated_at: row.get(3)?,
        })
    }

    fn message_from_row(row: &rusqlite::Row) -> rusqlite::Result<Message> {
        Ok(Message {
            id: row.get(0)?,
            session_id: row.get(1)?,
            role: row.get(2)?,
            content: row.get(3)?,
            created_at: row.get(4)?,
        })
    }

    /// Creates a new session. Fails if `id` already exists.
    pub fn create_session(&self, id: &str, title: &str) -> Result<Session> {
        let now = now_unix();
        let conn = self.lock();
        conn.execute(
            "INSERT INTO sessions (id, title, created_at, updated_at) VALUES (?1, ?2, ?3, ?3)",
            params![id, title, now],
        )?;
        Ok(Session {
            id: id.to_string(),
            title: title.to_string(),
            created_at: now,
            updated_at: now,
        })
    }

    /// Fetches one session by id, or `None` when it does not exist.
    pub fn get_session(&self, id: &str) -> Result<Option<Session>> {
        let conn = self.lock();
        let mut stmt =
            conn.prepare("SELECT id, title, created_at, updated_at FROM sessions WHERE id = ?1")?;
        let mut rows = stmt.query(params![id])?;
        match rows.next()? {
            Some(row) => Ok(Some(Self::session_from_row(row)?)),
            None => Ok(None),
        }
    }

    /// Create the session when missing, otherwise bump its `updated_at`.
    /// Idempotent — safe to call on every chat turn for the session id.
    /// The `title` is only used when the row is created.
    pub fn touch_session(&self, id: &str, title: &str) -> Result<Session> {
        if self.get_session(id)?.is_some() {
            let now = now_unix();
            self.lock().execute(
                "UPDATE sessions SET updated_at = ?1 WHERE id = ?2",
                params![now, id],
            )?;
            // The row existed a moment ago; re-fetch it after the bump.
            return self.get_session(id)?.ok_or_else(|| {
                crate::storage::StorageError::from(rusqlite::Error::QueryReturnedNoRows)
            });
        }
        self.create_session(id, title)
    }

    /// Lists all sessions, most recently active first.
    pub fn list_sessions(&self) -> Result<Vec<Session>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT id, title, created_at, updated_at FROM sessions ORDER BY updated_at DESC, id ASC",
        )?;
        let sessions = stmt
            .query_map([], Self::session_from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(sessions)
    }

    /// Renames a session (and bumps `updated_at`). Returns `false` on unknown id.
    pub fn rename_session(&self, id: &str, title: &str) -> Result<bool> {
        let conn = self.lock();
        let changed = conn.execute(
            "UPDATE sessions SET title = ?1, updated_at = ?2 WHERE id = ?3",
            params![title, now_unix(), id],
        )?;
        Ok(changed > 0)
    }

    /// Deletes a session and all its messages in one transaction.
    /// Returns `false` when the id does not exist.
    pub fn delete_session(&self, id: &str) -> Result<bool> {
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        // Explicit delete keeps this correct even if foreign_keys were off.
        tx.execute("DELETE FROM messages WHERE session_id = ?1", params![id])?;
        let changed = tx.execute("DELETE FROM sessions WHERE id = ?1", params![id])?;
        tx.commit()?;
        Ok(changed > 0)
    }

    /// Appends a message and bumps the session's `updated_at` atomically.
    /// Fails when the session does not exist (foreign key).
    pub fn append_message(&self, session_id: &str, role: &str, content: &str) -> Result<Message> {
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        let now = now_unix();
        tx.execute(
            "INSERT INTO messages (session_id, role, content, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![session_id, role, content, now],
        )?;
        let id = tx.last_insert_rowid();
        tx.execute(
            "UPDATE sessions SET updated_at = ?1 WHERE id = ?2",
            params![now, session_id],
        )?;
        tx.commit()?;
        Ok(Message {
            id,
            session_id: session_id.to_string(),
            role: role.to_string(),
            content: content.to_string(),
            created_at: now,
        })
    }

    /// Atomically claim the messages stored under `from` for the
    /// session `to` (session-scoping migration, Amendment A — no
    /// clean break): when `to` has no messages yet and `from` has
    /// some, every `from` message is re-keyed to `to` in ONE
    /// transaction, the `from` session row is removed, and `true`
    /// is returned. When `to` already has history, or `from` has
    /// none, nothing changes and `false` is returned — so when two
    /// bots race to claim the same legacy (pre-scoping) session,
    /// exactly one of them wins it and the other starts with its
    /// own empty history instead of a copy of the legacy one.
    /// Message ids and timestamps are preserved (a plain UPDATE of
    /// `session_id`); the FTS sync trigger re-indexes each row
    /// under the new session id.
    pub fn claim_messages(&self, from: &str, to: &str) -> Result<bool> {
        if from == to {
            return Ok(false);
        }
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        let target: i64 = tx.query_row(
            "SELECT COUNT(*) FROM messages WHERE session_id = ?1",
            params![to],
            |row| row.get(0),
        )?;
        if target > 0 {
            return Ok(false);
        }
        let source: i64 = tx.query_row(
            "SELECT COUNT(*) FROM messages WHERE session_id = ?1",
            params![from],
            |row| row.get(0),
        )?;
        if source == 0 {
            return Ok(false);
        }
        // The target session row must exist before the UPDATE
        // (messages.session_id is a foreign key): copy the source
        // row's title/timestamps when it exists, else create a
        // minimal row named after the target.
        tx.execute(
            "INSERT OR IGNORE INTO sessions (id, title, created_at, updated_at) \
             SELECT ?1, title, created_at, updated_at FROM sessions WHERE id = ?2",
            params![to, from],
        )?;
        let title: String = to.chars().take(100).collect();
        tx.execute(
            "INSERT OR IGNORE INTO sessions (id, title, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?3)",
            params![to, title, now_unix()],
        )?;
        tx.execute(
            "UPDATE messages SET session_id = ?1 WHERE session_id = ?2",
            params![to, from],
        )?;
        tx.execute("DELETE FROM sessions WHERE id = ?1", params![from])?;
        tx.commit()?;
        Ok(true)
    }

    /// Lists a session's messages in insertion order.
    pub fn list_messages(&self, session_id: &str) -> Result<Vec<Message>> {
        self.message_tail(session_id, -1, 1)
    }

    // Keep the current message plus the anchored history window. Count and read
    // in one SQLite snapshot so concurrent appends cannot shift the cache boundary.
    pub(crate) fn message_tail(&self, session_id: &str, limit: i64, epoch: i64) -> Result<Vec<Message>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT id, session_id, role, content, created_at FROM messages WHERE session_id = ?1
             ORDER BY id DESC LIMIT CASE WHEN ?2 < 0 THEN -1 ELSE ?2 + 1 +
                (SELECT max(0, count(*) - ?2 - 1) % ?3 FROM messages WHERE session_id = ?1) END",
        )?;
        let mut messages = stmt
            .query_map(params![session_id, limit, epoch.max(1)], Self::message_from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        messages.reverse();
        Ok(messages)
    }

    /// Deletes one message by row id. Returns `false` when unknown.
    pub fn delete_message(&self, id: i64) -> Result<bool> {
        let conn = self.lock();
        let changed = conn.execute("DELETE FROM messages WHERE id = ?1", params![id])?;
        Ok(changed > 0)
    }

    /// Removes all messages of a session, keeping the session itself.
    /// Returns the number of messages removed.
    pub fn clear_messages(&self, session_id: &str) -> Result<u64> {
        let conn = self.lock();
        let changed =
            conn.execute("DELETE FROM messages WHERE session_id = ?1", params![session_id])?;
        Ok(changed as u64)
    }

    /// Number of messages in a session.
    pub fn message_count(&self, session_id: &str) -> Result<u64> {
        let conn = self.lock();
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM messages WHERE session_id = ?1",
            params![session_id],
            |row| row.get(0),
        )?;
        Ok(count as u64)
    }

    /// Full-text search over the text of every message in every
    /// session, best match first (BM25 rank, newest first on ties).
    ///
    /// Backed by the `messages_fts` FTS5 index (trigram tokenizer —
    /// see `schema.sql`), so substring matching works for spaceless
    /// CJK text as well as space-separated languages; Vietnamese
    /// diacritics are significant, so search with the wording the
    /// conversations themselves use.
    ///
    /// This is the UNSCOPED variant: it exists for owner-surface
    /// callers (the owner's own bot-less chat). Bot turns must use
    /// [`SessionStore::search_messages_scoped`] — see the
    /// `session_search` tool for the scoping rules.
    pub fn search_messages(&self, query: &str, limit: usize) -> Result<Vec<SessionSearchHit>> {
        self.search_messages_impl(query, limit, None)
    }

    /// Full-text search restricted to an explicit allowlist of
    /// session ids. An empty allowlist matches nothing (fail closed:
    /// a caller that cannot prove any session is its own gets no
    /// results, never the global search). Session ids are bound as
    /// parameters, never interpolated.
    pub fn search_messages_scoped(
        &self,
        query: &str,
        limit: usize,
        allowed_session_ids: &[String],
    ) -> Result<Vec<SessionSearchHit>> {
        if allowed_session_ids.is_empty() {
            return Ok(Vec::new());
        }
        self.search_messages_impl(query, limit, Some(allowed_session_ids))
    }

    fn search_messages_impl(
        &self,
        query: &str,
        limit: usize,
        allowed_session_ids: Option<&[String]>,
    ) -> Result<Vec<SessionSearchHit>> {
        let expr = fts_match_expr(query);
        if expr.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.lock();
        // Snippet window is 120 tokens: under the trigram tokenizer a
        // "token" is ~1 character position (same sizing as the
        // knowledge base search). Matched terms are wrapped in « ».
        let (sql, bind_sessions): (String, Vec<String>) = match allowed_session_ids {
            Some(ids) => {
                let marks = vec!["?"; ids.len()].join(", ");
                (
                    format!(
                        "SELECT session_id, role, snippet(messages_fts, 0, '«', '»', '…', 120), created_at \
                         FROM messages_fts WHERE messages_fts MATCH ? AND session_id IN ({marks}) \
                         ORDER BY bm25(messages_fts), created_at DESC LIMIT ?",
                        marks = marks
                    ),
                    ids.to_vec(),
                )
            }
            None => (
                "SELECT session_id, role, snippet(messages_fts, 0, '«', '»', '…', 120), created_at \
                 FROM messages_fts WHERE messages_fts MATCH ? \
                 ORDER BY bm25(messages_fts), created_at DESC LIMIT ?"
                    .to_string(),
                Vec::new(),
            ),
        };
        let mut stmt = conn.prepare(&sql)?;
        let mut params: Vec<rusqlite::types::Value> =
            vec![rusqlite::types::Value::Text(expr)];
        params.extend(
            bind_sessions
                .into_iter()
                .map(rusqlite::types::Value::Text),
        );
        params.push(rusqlite::types::Value::Integer(limit as i64));
        let hits = stmt
            .query_map(rusqlite::params_from_iter(params), |row| {
                Ok(SessionSearchHit {
                    session_id: row.get(0)?,
                    role: row.get(1)?,
                    snippet: row.get(2)?,
                    created_at: row.get(3)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(hits)
    }
}

/// One match from [`SessionStore::search_messages`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSearchHit {
    /// Session the matching message belongs to.
    pub session_id: String,
    /// Role of the matching message (`"user"`, `"assistant"`, ...).
    pub role: String,
    /// Excerpt of the message around the match, with matched terms
    /// wrapped in `«` `»`.
    pub snippet: String,
    /// Message creation time, Unix epoch seconds.
    pub created_at: i64,
}

/// Build an FTS5 MATCH expression from free text: each word becomes a
/// quoted term, terms are OR-ed (recall first; BM25 does the ranking).
/// Terms need >= 3 characters: the trigram tokenizer cannot index
/// anything shorter (a 1–2 char term would silently match nothing).
/// Mirrors the knowledge base's query builder in `tools/knowledge.rs`.
fn fts_match_expr(query: &str) -> String {
    query
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| t.chars().count() >= 3)
        .map(|t| format!("\"{}\"", t.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(" OR ")
}

#[cfg(test)]
mod tests {
    use super::super::open_test_db;

    #[test]
    fn session_crud_round_trip() {
        let db = open_test_db();
        let store = db.sessions();

        let created = store.create_session("s1", "First chat").expect("create");
        assert_eq!(created.id, "s1");
        assert_eq!(created.title, "First chat");
        assert!(created.created_at > 0);
        assert_eq!(created.created_at, created.updated_at);

        let fetched = store.get_session("s1").expect("get").expect("exists");
        assert_eq!(fetched, created);

        assert!(store.get_session("nope").expect("get").is_none());

        assert!(store.rename_session("s1", "Renamed").expect("rename"));
        assert_eq!(store.get_session("s1").expect("get").expect("exists").title, "Renamed");
        assert!(!store.rename_session("nope", "x").expect("rename missing"));

        assert!(store.delete_session("s1").expect("delete"));
        assert!(store.get_session("s1").expect("get").is_none());
        assert!(!store.delete_session("s1").expect("delete again"));
    }

    #[test]
    fn list_sessions_orders_by_recent_activity() {
        let db = open_test_db();
        let store = db.sessions();

        store.create_session("old", "Old").expect("create old");
        store.create_session("new", "New").expect("create new");
        // Pin deterministic timestamps: second-resolution clocks make
        // wall-clock ordering flaky when both rows are created in the
        // same second.
        {
            let conn = store.lock();
            conn.execute("UPDATE sessions SET updated_at = 100 WHERE id = 'old'", [])
                .expect("backdate old");
            conn.execute("UPDATE sessions SET updated_at = 200 WHERE id = 'new'", [])
                .expect("backdate new");
        }

        let ids: Vec<String> = store
            .list_sessions()
            .expect("list")
            .into_iter()
            .map(|s| s.id)
            .collect();
        assert_eq!(ids, vec!["new".to_string(), "old".to_string()]);

        // A new message bumps updated_at to "now", moving "old" to the front.
        store.append_message("old", "user", "hello").expect("append");
        let ids: Vec<String> = store
            .list_sessions()
            .expect("list")
            .into_iter()
            .map(|s| s.id)
            .collect();
        assert_eq!(ids[0], "old");
    }

    #[test]
    fn prompt_tail_matches_anchored_history() {
        use crate::server::routes::bots::{history_window, HISTORY_ANCHOR_EPOCH, HISTORY_VERBATIM_RECENT};
        let db = open_test_db();
        let store = db.sessions();
        store.create_session("s", "t").unwrap();
        let mut all = Vec::new();
        for n in 0..60 {
            all.push(store.append_message("s", "user", "hello").unwrap());
            let (start, _) = history_window(n, 20, HISTORY_VERBATIM_RECENT);
            assert_eq!(store.message_tail("s", 20, HISTORY_ANCHOR_EPOCH as i64).unwrap(), all[start..]);
        }
        assert_eq!(store.list_messages("s").unwrap(), all);
    }

    #[test]
    fn message_crud_round_trip() {
        let db = open_test_db();
        let store = db.sessions();
        store.create_session("s1", "t").expect("create");

        let m1 = store.append_message("s1", "user", "hello").expect("append");
        let m2 = store.append_message("s1", "assistant", "hi there").expect("append");
        assert!(m2.id > m1.id);
        assert_eq!(m1.role, "user");
        assert_eq!(m2.content, "hi there");

        let messages = store.list_messages("s1").expect("list");
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0], m1);
        assert_eq!(messages[1], m2);
        assert_eq!(store.message_count("s1").expect("count"), 2);

        assert!(store.delete_message(m1.id).expect("delete message"));
        assert!(!store.delete_message(m1.id).expect("delete again"));
        assert_eq!(store.list_messages("s1").expect("list").len(), 1);

        assert_eq!(store.clear_messages("s1").expect("clear"), 1);
        assert!(store.list_messages("s1").expect("list").is_empty());
    }

    #[test]
    fn delete_session_removes_its_messages() {
        let db = open_test_db();
        let store = db.sessions();
        store.create_session("s1", "t").expect("create");
        store.create_session("s2", "t").expect("create");
        store.append_message("s1", "user", "a").expect("append");
        store.append_message("s2", "user", "b").expect("append");

        assert!(store.delete_session("s1").expect("delete"));
        assert!(store.list_messages("s1").expect("list").is_empty());
        // The other session is untouched.
        assert_eq!(store.list_messages("s2").expect("list").len(), 1);
    }

    #[test]
    fn session_search_finds_messages_across_sessions() {
        let db = open_test_db();
        let store = db.sessions();
        store.create_session("s1", "Chat 1").expect("create s1");
        store.create_session("s2", "Chat 2").expect("create s2");
        store
            .append_message("s1", "user", "Cuộc họp bàn về giá vàng được dời sang thứ Sáu tuần sau.")
            .expect("append vi");
        store
            .append_message("s1", "assistant", "Đã rõ, tôi sẽ nhắc bạn vào thứ Năm.")
            .expect("append filler");
        store
            .append_message("s2", "user", "项目代号是天琴七号，预算为八百八十万元人民币。")
            .expect("append zh");

        // Vietnamese with diacritics: matches in s1 only, role and
        // session id ride along, matched terms are marked in the
        // snippet.
        let hits = store.search_messages("giá vàng", 5).expect("search vi");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].session_id, "s1");
        assert_eq!(hits[0].role, "user");
        assert!(hits[0].snippet.contains("vàng"), "snippet: {}", hits[0].snippet);
        assert!(hits[0].snippet.contains('«'), "snippet: {}", hits[0].snippet);
        assert!(hits[0].created_at > 0);

        // Chinese: a spaceless term matches mid-sentence in s2.
        let hits = store.search_messages("天琴七号", 5).expect("search zh");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].session_id, "s2");
        assert!(hits[0].snippet.contains("天琴"), "snippet: {}", hits[0].snippet);

        // No match anywhere → empty, not an error.
        assert!(store.search_messages("zxqwkj", 5).expect("search none").is_empty());
        // Terms under 3 chars cannot be indexed by the trigram
        // tokenizer; the search degrades to "no terms, no hits".
        assert!(store.search_messages("a b", 5).expect("search short").is_empty());
        assert!(store.search_messages("", 5).expect("search empty").is_empty());
    }

    #[test]
    fn session_search_stays_in_sync_with_edits() {
        let db = open_test_db();
        let store = db.sessions();
        store.create_session("s1", "t").expect("create");
        let m1 = store.append_message("s1", "user", "vàng tăng mạnh").expect("a1");
        store.append_message("s1", "assistant", "vàng giảm nhẹ").expect("a2");
        store.append_message("s1", "user", "vàng đi ngang").expect("a3");

        assert_eq!(store.search_messages("vàng", 10).expect("search").len(), 3);
        // The limit is honored.
        assert_eq!(store.search_messages("vàng", 2).expect("search").len(), 2);

        // Deletes flow through the sync trigger.
        assert!(store.delete_message(m1.id).expect("delete"));
        assert_eq!(store.search_messages("vàng", 10).expect("search").len(), 2);
        store.clear_messages("s1").expect("clear");
        assert!(store.search_messages("vàng", 10).expect("search").is_empty());
    }

    #[test]
    fn session_search_scoped_only_returns_allowlisted_sessions() {
        let db = open_test_db();
        let store = db.sessions();
        store.create_session("s1", "Chat 1").expect("create s1");
        store.create_session("s2", "Chat 2").expect("create s2");
        store
            .append_message("s1", "user", "the shared keyword is mango-one")
            .expect("append s1");
        store
            .append_message("s2", "user", "the shared keyword is mango-two")
            .expect("append s2");

        // Unscoped finds both; scoped to s1 finds only s1's hit.
        assert_eq!(store.search_messages("mango", 10).expect("search").len(), 2);
        let hits = store
            .search_messages_scoped("mango", 10, &["s1".to_string()])
            .expect("scoped search");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].session_id, "s1");
        // Matched terms are wrapped in « », so check the marked term.
        assert!(hits[0].snippet.contains("«mango»"), "snippet: {}", hits[0].snippet);

        // An allowlist naming only a session without matches is empty.
        assert!(store
            .search_messages_scoped("mango", 10, &["ghost".to_string()])
            .expect("scoped ghost")
            .is_empty());
        // Fail closed: an empty allowlist is NOT the global search.
        assert!(store
            .search_messages_scoped("mango", 10, &[])
            .expect("scoped empty")
            .is_empty());
    }

    #[test]
    fn append_to_missing_session_fails() {
        let db = open_test_db();
        let store = db.sessions();
        assert!(store.append_message("ghost", "user", "hi").is_err());
    }

    #[test]
    fn touch_session_creates_then_bumps() {
        let db = open_test_db();
        let store = db.sessions();

        let first = store.touch_session("s1", "First").expect("touch create");
        assert_eq!(first.id, "s1");
        assert_eq!(first.title, "First");
        assert_eq!(first.created_at, first.updated_at);

        // Second touch must not fail and must not change the title.
        let second = store.touch_session("s1", "Other").expect("touch again");
        assert_eq!(second.id, "s1");
        assert_eq!(second.title, "First");
        assert!(second.updated_at >= first.updated_at);

        // The session shows up in the listing.
        let ids: Vec<String> = store
            .list_sessions()
            .expect("list")
            .into_iter()
            .map(|s| s.id)
            .collect();
        assert_eq!(ids, vec!["s1".to_string()]);
    }

    #[test]
    fn claim_messages_moves_history_to_empty_target_exactly_once() {
        let db = open_test_db();
        let store = db.sessions();
        store.create_session("legacy", "Legacy chat").expect("create legacy");
        store.create_session("other", "Other").expect("create other");
        let m1 = store.append_message("legacy", "user", "first").expect("a1");
        let m2 = store.append_message("legacy", "assistant", "second").expect("a2");
        store.append_message("other", "user", "untouched").expect("a3");

        // First claim wins: ids, order and content are preserved,
        // the legacy session row is gone, other sessions untouched.
        assert!(store.claim_messages("legacy", "scoped-a").expect("claim"));
        let moved = store.list_messages("scoped-a").expect("list scoped");
        assert_eq!(moved.len(), 2);
        assert_eq!(moved[0].id, m1.id);
        assert_eq!(moved[1].id, m2.id);
        assert_eq!(moved[0].content, "first");
        assert_eq!(moved[1].content, "second");
        assert!(store.list_messages("legacy").expect("list legacy").is_empty());
        assert!(store.get_session("legacy").expect("get legacy").is_none());
        assert_eq!(
            store.get_session("scoped-a").expect("get scoped").expect("exists").title,
            "Legacy chat"
        );
        assert_eq!(store.list_messages("other").expect("list other").len(), 1);

        // A second bot claiming the same legacy name gets nothing:
        // the legacy history is already owned, never copied twice.
        assert!(!store.claim_messages("legacy", "scoped-b").expect("claim b"));
        assert!(store.list_messages("scoped-b").expect("list b").is_empty());
        // And a claim onto a target that already has history is a no-op.
        store.create_session("legacy2", "t").expect("create legacy2");
        store.append_message("legacy2", "user", "x").expect("append");
        assert!(!store.claim_messages("legacy2", "scoped-a").expect("claim onto full"));
        assert_eq!(store.list_messages("scoped-a").expect("list scoped").len(), 2);
        assert_eq!(store.list_messages("legacy2").expect("list legacy2").len(), 1);
        // Self-claim and missing-source claims are no-ops.
        assert!(!store.claim_messages("scoped-a", "scoped-a").expect("self claim"));
        assert!(!store.claim_messages("ghost", "scoped-b").expect("ghost claim"));
        // Search follows the moved rows to the new session id.
        let hits = store.search_messages("first", 5).expect("search");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].session_id, "scoped-a");
    }

    #[test]
    fn duplicate_session_id_fails() {
        let db = open_test_db();
        let store = db.sessions();
        store.create_session("s1", "t").expect("create");
        assert!(store.create_session("s1", "t").is_err());
    }
}
