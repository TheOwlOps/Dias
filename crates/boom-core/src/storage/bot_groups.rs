//! Bot groups: multi-bot chat rooms with a persisted message log.
//!
//! Tables (see `schema.sql`):
//! - `bot_groups` (`id` TEXT PK, `name` TEXT, `bot_ids` TEXT as a JSON array,
//!   `created_at` INTEGER epoch seconds)
//! - `bot_group_messages` (`id` TEXT PK, `group_id` TEXT, `bot_id` TEXT,
//!   `bot_name` TEXT, `text` TEXT, `created_at` INTEGER)
//!
//! Deleting a group deletes its messages as well (explicitly, in the same
//! transaction — the `ON DELETE CASCADE` foreign key is a backstop).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use rusqlite::{params, Connection, OptionalExtension};

use super::{now_unix, Result, StorageError};
use crate::groups::dm::{BotDM, DmStatus};
use crate::server::state::{BotGroup, BotGroupLastMessage, BotGroupMessage};

/// Process-wide id counters. Ids embed epoch seconds + process id + a
/// monotonic counter, so they are unique within a process; the `create` /
/// `add_message` retry loop covers the (near-impossible) cross-process
/// primary-key collision inside the same second.
static NEXT_GROUP: AtomicU64 = AtomicU64::new(0);
static NEXT_MESSAGE: AtomicU64 = AtomicU64::new(0);
static NEXT_DM: AtomicU64 = AtomicU64::new(0);

/// Build a group id of the form `bgroup_<epoch>_<pid>_<counter>`.
fn group_id() -> String {
    let n = NEXT_GROUP.fetch_add(1, Ordering::Relaxed);
    format!("bgroup_{}_{}_{}", now_unix(), std::process::id(), n)
}

/// Build a message id of the form `bmsg_<epoch>_<pid>_<counter>`.
fn message_id() -> String {
    let n = NEXT_MESSAGE.fetch_add(1, Ordering::Relaxed);
    format!("bmsg_{}_{}_{}", now_unix(), std::process::id(), n)
}

/// Build a DM id of the form `bdm_<epoch>_<pid>_<counter>`.
fn dm_id() -> String {
    let n = NEXT_DM.fetch_add(1, Ordering::Relaxed);
    format!("bdm_{}_{}_{}", now_unix(), std::process::id(), n)
}

fn is_constraint_violation(e: &rusqlite::Error) -> bool {
    matches!(
        e,
        rusqlite::Error::SqliteFailure(err, _)
            if err.code == rusqlite::ErrorCode::ConstraintViolation
    )
}

/// CRUD access to the `bot_groups` / `bot_group_messages` tables.
///
/// Borrows the shared [`Mutex<Connection>`] from [`super::Storage`].
/// Bot-existence validation lives one layer up (the server [`Storage`]
/// trait impls), so this store only deals with groups and messages.
pub struct BotGroupStore<'a> {
    conn: &'a Mutex<Connection>,
}

impl<'a> BotGroupStore<'a> {
    pub(crate) fn new(conn: &'a Mutex<Connection>) -> Self {
        BotGroupStore { conn }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn group_from_row(row: &rusqlite::Row) -> rusqlite::Result<BotGroup> {
        let bot_ids_json: String = row.get(2)?;
        let bot_ids: Vec<String> = serde_json::from_str(&bot_ids_json).unwrap_or_default();
        // Columns 5..=9 are the LEFT JOINed last message (preview-design
        // §1.1/§3): all NULL when the group has no messages.
        let last_message = match row.get::<_, Option<String>>(5)? {
            None => None,
            Some(id) => Some(BotGroupLastMessage {
                id,
                bot_id: row.get(6)?,
                bot_name: row.get(7)?,
                text: row.get(8)?,
                created_at: row.get(9)?,
            }),
        };
        Ok(BotGroup {
            id: row.get(0)?,
            name: row.get(1)?,
            bot_ids,
            // Column added later; old rows / old SELECTs may yield NULL.
            chief_bot_id: row.get::<_, Option<String>>(3)?,
            created_at: row.get(4)?,
            last_message,
        })
    }

    fn message_from_row(row: &rusqlite::Row) -> rusqlite::Result<BotGroupMessage> {
        Ok(BotGroupMessage {
            id: row.get(0)?,
            group_id: row.get(1)?,
            bot_id: row.get(2)?,
            bot_name: row.get(3)?,
            text: row.get(4)?,
            created_at: row.get(5)?,
            reactions: Vec::new(),
            // persist-memory slice: compile-only default for the new
            // flat trace fields on BotGroupMessage. The persist-sqlite
            // slice replaces this constructor with `record_from_row`,
            // which reads the real trace columns (indexes 6..=10).
            plan: Vec::new(),
            thought: None,
            narration: None,
            synthesis: false,
            dm_id: None,
        })
    }

    /// Creates a group. The id is generated; a primary-key collision
    /// (same second, reused process id) is retried with a fresh id.
    /// The chief defaults to the first bot in `bot_ids` (if any).
    pub fn create(&self, name: &str, bot_ids: &[String]) -> Result<BotGroup> {
        let bot_ids_json = serde_json::to_string(bot_ids)?;
        let created_at = now_unix();
        let chief_bot_id: Option<String> = bot_ids.first().cloned();
        let mut last_err: Option<rusqlite::Error> = None;
        for _ in 0..5 {
            let id = group_id();
            let conn = self.lock();
            match conn.execute(
                "INSERT INTO bot_groups (id, name, bot_ids, chief_bot_id, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![id, name, bot_ids_json, chief_bot_id, created_at],
            ) {
                Ok(_) => {
                    return Ok(BotGroup {
                        id,
                        name: name.to_string(),
                        bot_ids: bot_ids.to_vec(),
                        chief_bot_id: chief_bot_id.clone(),
                        created_at,
                        // A brand-new group has no messages yet.
                        last_message: None,
                    })
                }
                Err(e) if is_constraint_violation(&e) => last_err = Some(e),
                Err(e) => return Err(e.into()),
            }
        }
        Err(last_err
            .map(StorageError::from)
            .unwrap_or_else(|| StorageError::Sqlite(rusqlite::Error::InvalidQuery)))
    }

    /// Fetches one group by id, or `None` when it does not exist.
    pub fn get(&self, id: &str) -> Result<Option<BotGroup>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT g.id, g.name, g.bot_ids, g.chief_bot_id, g.created_at, \
                    lm.id, lm.bot_id, lm.bot_name, lm.text, lm.created_at \
               FROM bot_groups AS g \
               LEFT JOIN bot_group_messages AS lm \
                 ON lm.id = ( \
                      SELECT m.id \
                        FROM bot_group_messages AS m \
                       WHERE m.group_id = g.id \
                       ORDER BY m.created_at DESC, m.id DESC \
                       LIMIT 1 \
                    ) \
              WHERE g.id = ?1 \
              ORDER BY g.created_at ASC, g.id ASC",
        )?;
        let mut rows = stmt.query(params![id])?;
        match rows.next()? {
            Some(row) => Ok(Some(Self::group_from_row(row)?)),
            None => Ok(None),
        }
    }

    /// Lists all groups, oldest first.
    pub fn list(&self) -> Result<Vec<BotGroup>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT g.id, g.name, g.bot_ids, g.chief_bot_id, g.created_at, \
                    lm.id, lm.bot_id, lm.bot_name, lm.text, lm.created_at \
               FROM bot_groups AS g \
               LEFT JOIN bot_group_messages AS lm \
                 ON lm.id = ( \
                      SELECT m.id \
                        FROM bot_group_messages AS m \
                       WHERE m.group_id = g.id \
                       ORDER BY m.created_at DESC, m.id DESC \
                       LIMIT 1 \
                    ) \
              ORDER BY g.created_at ASC, g.id ASC",
        )?;
        let groups = stmt
            .query_map([], Self::group_from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(groups)
    }

    /// Deletes a group and all its messages. Returns `false` when the id
    /// does not exist.
    pub fn delete(&self, id: &str) -> Result<bool> {
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM bot_group_messages WHERE group_id = ?1", params![id])?;
        let changed = tx.execute("DELETE FROM bot_groups WHERE id = ?1", params![id])?;
        tx.commit()?;
        Ok(changed > 0)
    }

    /// Deletes all messages (and their reactions) of a group, keeping the
    /// group itself. Returns `false` when the group does not exist.
    pub fn clear_messages(&self, id: &str) -> Result<bool> {
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM bot_groups WHERE id = ?1)",
            params![id],
            |r| r.get(0),
        )?;
        if !exists {
            return Ok(false);
        }
        tx.execute(
            "DELETE FROM bot_group_message_reactions WHERE message_id IN \
             (SELECT id FROM bot_group_messages WHERE group_id = ?1)",
            params![id],
        )?;
        tx.execute("DELETE FROM bot_group_messages WHERE group_id = ?1", params![id])?;
        tx.commit()?;
        Ok(true)
    }

    /// Adds a bot to a group (idempotent — already a member is a no-op).
    /// Returns `None` when the group does not exist.
    /// The first bot ever added becomes chief when no chief is set.
    pub fn add_bot(&self, group_id: &str, bot_id: &str) -> Result<Option<BotGroup>> {
        let mut group = match self.get(group_id)? {
            Some(g) => g,
            None => return Ok(None),
        };
        if !group.bot_ids.iter().any(|b| b == bot_id) {
            group.bot_ids.push(bot_id.to_string());
            let json = serde_json::to_string(&group.bot_ids)?;
            // First member becomes chief when none is set.
            if group.chief_bot_id.is_none() && group.bot_ids.len() == 1 {
                group.chief_bot_id = Some(bot_id.to_string());
            }
            self.lock().execute(
                "UPDATE bot_groups SET bot_ids = ?1, chief_bot_id = ?2 WHERE id = ?3",
                params![json, group.chief_bot_id, group_id],
            )?;
        }
        Ok(Some(group))
    }

    /// Removes a bot from a group (not a member is a no-op).
    /// Returns `None` when the group does not exist.
    /// When the chief is removed, the first remaining member is promoted.
    pub fn remove_bot(&self, group_id: &str, bot_id: &str) -> Result<Option<BotGroup>> {
        let mut group = match self.get(group_id)? {
            Some(g) => g,
            None => return Ok(None),
        };
        if group.bot_ids.iter().any(|b| b == bot_id) {
            group.bot_ids.retain(|b| b != bot_id);
            // Chief left: promote the first remaining member (or clear).
            if group.chief_bot_id.as_deref() == Some(bot_id) {
                group.chief_bot_id = group.bot_ids.first().cloned();
            }
            let json = serde_json::to_string(&group.bot_ids)?;
            self.lock().execute(
                "UPDATE bot_groups SET bot_ids = ?1, chief_bot_id = ?2 WHERE id = ?3",
                params![json, group.chief_bot_id, group_id],
            )?;
        }
        Ok(Some(group))
    }

    /// Sets the chief-of-staff bot. The caller must validate that the bot
    /// is a group member. Returns `None` when the group does not exist.
    pub fn set_chief(&self, group_id: &str, bot_id: &str) -> Result<Option<BotGroup>> {
        let mut group = match self.get(group_id)? {
            Some(g) => g,
            None => return Ok(None),
        };
        group.chief_bot_id = Some(bot_id.to_string());
        self.lock().execute(
            "UPDATE bot_groups SET chief_bot_id = ?1 WHERE id = ?2",
            params![group.chief_bot_id, group_id],
        )?;
        Ok(Some(group))
    }

    /// Clears a stale chief pointer (e.g. the chief bot was deleted).
    pub fn clear_chief(&self, group_id: &str) -> Result<()> {
        self.lock().execute(
            "UPDATE bot_groups SET chief_bot_id = NULL WHERE id = ?1",
            params![group_id],
        )?;
        Ok(())
    }

    /// The effective chief: the designated chief when still a member,
    /// otherwise the first member, otherwise `None`.
    pub fn effective_chief(group: &BotGroup) -> Option<String> {
        match &group.chief_bot_id {
            Some(id) if group.bot_ids.iter().any(|b| b == id) => Some(id.clone()),
            _ => group.bot_ids.first().cloned(),
        }
    }

    /// Appends a message to a group's log. The id is generated; a
    /// primary-key collision is retried with a fresh id.
    pub fn add_message(
        &self,
        group_id: &str,
        bot_id: &str,
        bot_name: &str,
        text: &str,
    ) -> Result<BotGroupMessage> {
        let created_at = now_unix();
        let mut last_err: Option<rusqlite::Error> = None;
        for _ in 0..5 {
            let id = message_id();
            let conn = self.lock();
            match conn.execute(
                "INSERT INTO bot_group_messages (id, group_id, bot_id, bot_name, text, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![id, group_id, bot_id, bot_name, text, created_at],
            ) {
                Ok(_) => {
                    return Ok(BotGroupMessage {
                        id,
                        group_id: group_id.to_string(),
                        bot_id: bot_id.to_string(),
                        bot_name: bot_name.to_string(),
                        text: text.to_string(),
                        created_at,
                        reactions: Vec::new(),
                        // persist-memory slice: compile-only default —
                        // see message_from_row above. The sqlite slice's
                        // add_message_with_meta returns the real meta in
                        // its GroupMessageRecord instead.
                        plan: Vec::new(),
                        thought: None,
                        narration: None,
                        synthesis: false,
                        dm_id: None,
                    })
                }
                Err(e) if is_constraint_violation(&e) => last_err = Some(e),
                Err(e) => return Err(e.into()),
            }
        }
        Err(last_err
            .map(StorageError::from)
            .unwrap_or_else(|| StorageError::Sqlite(rusqlite::Error::InvalidQuery)))
    }

    /// All messages in a group, oldest first.
    pub fn list_messages(&self, group_id: &str) -> Result<Vec<BotGroupMessage>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT id, group_id, bot_id, bot_name, text, created_at
             FROM bot_group_messages WHERE group_id = ?1
             ORDER BY created_at ASC, id ASC",
        )?;
        let mut messages = stmt
            .query_map(params![group_id], Self::message_from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(stmt);
        // Attach reactions (single-user: every row means "reacted").
        let ids: Vec<String> = messages.iter().map(|m| m.id.clone()).collect();
        let by_id = Self::reactions_for_locked(&conn, &ids)?;
        for m in messages.iter_mut() {
            if let Some(emojis) = by_id.get(&m.id) {
                m.reactions = emojis
                    .iter()
                    .map(|e| crate::server::state::MessageReaction {
                        emoji: e.clone(),
                        count: 1,
                        reacted: true,
                    })
                    .collect();
            }
        }
        Ok(messages)
    }

    /// Which group a message belongs to (`None` when unknown).
    pub fn message_group(&self, message_id: &str) -> Result<Option<String>> {
        let conn = self.lock();
        let group: Option<String> = conn
            .query_row(
                "SELECT group_id FROM bot_group_messages WHERE id = ?1",
                params![message_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(StorageError::from)?;
        Ok(group)
    }

    /// Toggle an emoji reaction on a message. Returns `true` when the
    /// reaction is now present, `false` when it was removed.
    pub fn toggle_reaction(&self, message_id: &str, emoji: &str) -> Result<bool> {
        let conn = self.lock();
        let exists: bool = conn
            .query_row(
                "SELECT 1 FROM bot_group_message_reactions WHERE message_id = ?1 AND emoji = ?2",
                params![message_id, emoji],
                |_| Ok(()),
            )
            .optional()
            .map_err(StorageError::from)?
            .is_some();
        if exists {
            conn.execute(
                "DELETE FROM bot_group_message_reactions WHERE message_id = ?1 AND emoji = ?2",
                params![message_id, emoji],
            )?;
            Ok(false)
        } else {
            conn.execute(
                "INSERT INTO bot_group_message_reactions (message_id, emoji, created_at) VALUES (?1, ?2, ?3)",
                params![message_id, emoji, now_unix()],
            )?;
            Ok(true)
        }
    }

    /// Current reactions for one message, as aggregates.
    pub fn reactions_for_message(
        &self,
        message_id: &str,
    ) -> Result<Vec<crate::server::state::MessageReaction>> {
        let conn = self.lock();
        let mut by_id = Self::reactions_for_locked(&conn, std::slice::from_ref(&message_id.to_string()))?;
        Ok(by_id.remove(&message_id.to_string()).map_or(Vec::new(), |emojis| {
            emojis
                .into_iter()
                .map(|e| crate::server::state::MessageReaction {
                    emoji: e,
                    count: 1,
                    reacted: true,
                })
                .collect()
        }))
    }

    fn reactions_for_locked(
        conn: &std::sync::MutexGuard<'_, Connection>,
        message_ids: &[String],
    ) -> Result<std::collections::HashMap<String, Vec<String>>> {
        use std::collections::HashMap;
        let mut map: HashMap<String, Vec<String>> = HashMap::new();
        if message_ids.is_empty() {
            return Ok(map);
        }
        let placeholders = message_ids.iter().map(|_| "?").collect::<Vec<_>>().join(",");
        let sql = format!(
            "SELECT message_id, emoji FROM bot_group_message_reactions WHERE message_id IN ({placeholders}) ORDER BY created_at ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        // rusqlite params with a dynamic list: bind positionally.
        let params_vec: Vec<&dyn rusqlite::ToSql> = message_ids
            .iter()
            .map(|s| s as &dyn rusqlite::ToSql)
            .collect();
        let rows = stmt.query_map(params_vec.as_slice(), |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (mid, emoji) = row?;
            map.entry(mid).or_default().push(emoji);
        }
        Ok(map)
    }

    // ------------------------------------------------------------------
    // Bot-to-bot DMs
    // ------------------------------------------------------------------

    fn dm_from_row(row: &rusqlite::Row) -> rusqlite::Result<BotDM> {
        let status_str: String = row.get(8)?;
        Ok(BotDM {
            id: row.get(0)?,
            group_id: row.get(1)?,
            from_bot_id: row.get(2)?,
            from_bot_name: row.get(3)?,
            to_bot_id: row.get(4)?,
            to_bot_name: row.get(5)?,
            task: row.get(6)?,
            context: row.get(7)?,
            reply: row.get(9)?,
            status: DmStatus::from_str(&status_str),
            depth: row.get::<_, i64>(10)? as u8,
            reply_to_msg_id: row.get(11)?,
            created_at: row.get(12)?,
        })
    }

    /// Persist a new DM (status starts as `pending`). The id is generated;
    /// a primary-key collision is retried with a fresh id.
    /// `group_id` is `None` for global DMs (bots share no group).
    #[allow(clippy::too_many_arguments)]
    pub fn create_dm(
        &self,
        group_id: Option<&str>,
        from_bot_id: &str,
        from_bot_name: &str,
        to_bot_id: &str,
        to_bot_name: &str,
        task: &str,
        context: &str,
        depth: u8,
        reply_to_msg_id: Option<&str>,
    ) -> Result<BotDM> {
        let created_at = now_unix();
        let mut last_err: Option<rusqlite::Error> = None;
        for _ in 0..5 {
            let id = dm_id();
            let conn = self.lock();
            match conn.execute(
                "INSERT INTO bot_dms (id, group_id, from_bot_id, from_bot_name, to_bot_id, to_bot_name, task, context, reply, status, depth, reply_to_msg_id, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL, 'pending', ?9, ?10, ?11)",
                params![
                    id,
                    group_id,
                    from_bot_id,
                    from_bot_name,
                    to_bot_id,
                    to_bot_name,
                    task,
                    context,
                    depth as i64,
                    reply_to_msg_id,
                    created_at
                ],
            ) {
                Ok(_) => {
                    return Ok(BotDM {
                        id,
                        group_id: group_id.map(|s| s.to_string()),
                        from_bot_id: from_bot_id.to_string(),
                        from_bot_name: from_bot_name.to_string(),
                        to_bot_id: to_bot_id.to_string(),
                        to_bot_name: to_bot_name.to_string(),
                        task: task.to_string(),
                        context: context.to_string(),
                        reply: None,
                        status: DmStatus::Pending,
                        depth,
                        reply_to_msg_id: reply_to_msg_id.map(|s| s.to_string()),
                        created_at,
                    })
                }
                Err(e) if is_constraint_violation(&e) => last_err = Some(e),
                Err(e) => return Err(e.into()),
            }
        }
        Err(last_err
            .map(StorageError::from)
            .unwrap_or_else(|| StorageError::Sqlite(rusqlite::Error::InvalidQuery)))
    }

    /// Update a DM's reply and terminal status (`replied` | `timeout` | `failed`).
    pub fn resolve_dm(
        &self,
        dm_id: &str,
        reply: Option<&str>,
        status: DmStatus,
    ) -> Result<bool> {
        debug_assert!(
            matches!(status, DmStatus::Replied | DmStatus::Timeout | DmStatus::Failed),
            "resolve_dm is for terminal statuses only"
        );
        let changed = self.lock().execute(
            "UPDATE bot_dms SET reply = ?1, status = ?2 WHERE id = ?3",
            params![reply, status.as_str(), dm_id],
        )?;
        Ok(changed > 0)
    }

    /// Fetch one DM by id, or `None`.
    pub fn get_dm(&self, dm_id: &str) -> Result<Option<BotDM>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT id, group_id, from_bot_id, from_bot_name, to_bot_id, to_bot_name, task, context, status, reply, depth, reply_to_msg_id, created_at
             FROM bot_dms WHERE id = ?1",
        )?;
        let mut rows = stmt.query(params![dm_id])?;
        match rows.next()? {
            Some(row) => Ok(Some(Self::dm_from_row(row)?)),
            None => Ok(None),
        }
    }

    /// All DMs in a group, oldest first.
    pub fn list_dms(&self, group_id: &str) -> Result<Vec<BotDM>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT id, group_id, from_bot_id, from_bot_name, to_bot_id, to_bot_name, task, context, status, reply, depth, reply_to_msg_id, created_at
             FROM bot_dms WHERE group_id = ?1
             ORDER BY created_at ASC, id ASC",
        )?;
        let dms = stmt
            .query_map(params![group_id], Self::dm_from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(dms)
    }

    /// All global DMs (`group_id IS NULL`), oldest first — the DM inbox.
    pub fn list_global_dms(&self) -> Result<Vec<BotDM>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT id, group_id, from_bot_id, from_bot_name, to_bot_id, to_bot_name, task, context, status, reply, depth, reply_to_msg_id, created_at
             FROM bot_dms WHERE group_id IS NULL
             ORDER BY created_at ASC, id ASC",
        )?;
        let dms = stmt
            .query_map([], Self::dm_from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(dms)
    }
}

#[cfg(test)]
mod tests {
    use super::super::open_test_db;
    use super::BotGroupStore;

    #[test]
    fn group_crud_round_trip() {
        let db = open_test_db();
        let store = db.bot_groups();

        assert!(store.list().expect("list").is_empty());
        assert!(store.get("nope").expect("get").is_none());

        let created = store
            .create("Team", &["b1".to_string(), "b2".to_string()])
            .expect("create");
        assert!(!created.id.is_empty());
        assert_eq!(created.name, "Team");
        assert_eq!(created.bot_ids, vec!["b1".to_string(), "b2".to_string()]);
        // Chief defaults to the first member.
        assert_eq!(created.chief_bot_id, Some("b1".to_string()));
        assert!(created.created_at > 0);

        let fetched = store.get(&created.id).expect("get").expect("exists");
        assert_eq!(fetched.id, created.id);
        assert_eq!(fetched.name, "Team");

        let groups = store.list().expect("list");
        assert_eq!(groups.len(), 1);

        // Empty bot list is fine at the store level (validation is above).
        let empty = store.create("Solo", &[]).expect("create empty");
        assert!(empty.bot_ids.is_empty());
        assert_ne!(empty.id, created.id);
        assert_eq!(store.list().expect("list").len(), 2);

        assert!(store.delete(&created.id).expect("delete"));
        assert!(store.get(&created.id).expect("get").is_none());
        assert!(!store.delete(&created.id).expect("delete again"));
        assert_eq!(store.list().expect("list").len(), 1);
    }

    #[test]
    fn clear_messages_keeps_group_and_drops_history() {
        let db = open_test_db();
        let store = db.bot_groups();

        let g = store
            .create("Team", &["b1".to_string(), "b2".to_string()])
            .expect("create");
        store
            .add_message(&g.id, "b1", "Bot One", "hello")
            .expect("add msg");
        store
            .add_message(&g.id, "", "You", "hi team")
            .expect("add msg");
        assert_eq!(store.list_messages(&g.id).expect("list").len(), 2);

        assert!(store.clear_messages(&g.id).expect("clear"));
        assert!(store.list_messages(&g.id).expect("list").is_empty());
        // The group itself survives a clear.
        let fetched = store.get(&g.id).expect("get").expect("exists");
        assert_eq!(fetched.bot_ids.len(), 2);
        // Clearing an already-empty group still reports success.
        assert!(store.clear_messages(&g.id).expect("clear again"));
        // Unknown group → false.
        assert!(!store.clear_messages("nope").expect("clear missing"));
    }

    #[test]
    fn chief_assignment_and_reassignment() {
        let db = open_test_db();
        let store = db.bot_groups();

        // Empty group → no chief.
        let g = store.create("Solo", &[]).expect("create");
        assert_eq!(g.chief_bot_id, None);
        assert_eq!(BotGroupStore::effective_chief(&g), None);

        // First bot added becomes chief.
        let g = store.add_bot(&g.id, "b1").expect("add").expect("exists");
        assert_eq!(g.chief_bot_id, Some("b1".to_string()));

        // Second bot added does not steal chief.
        let g = store.add_bot(&g.id, "b2").expect("add").expect("exists");
        assert_eq!(g.chief_bot_id, Some("b1".to_string()));

        // Explicit reassignment.
        let g = store.set_chief(&g.id, "b2").expect("set").expect("exists");
        assert_eq!(g.chief_bot_id, Some("b2".to_string()));

        // Chief removed → first remaining member promoted.
        let g = store.remove_bot(&g.id, "b2").expect("remove").expect("exists");
        assert_eq!(g.chief_bot_id, Some("b1".to_string()));

        // Last member removed → chief cleared.
        let g = store.remove_bot(&g.id, "b1").expect("remove").expect("exists");
        assert_eq!(g.chief_bot_id, None);

        // Unknown group → None.
        assert!(store.set_chief("nope", "b1").expect("set missing").is_none());
    }

    #[test]
    fn effective_chief_falls_back_to_first_member() {
        let db = open_test_db();
        let store = db.bot_groups();
        let g = store.create("Team", &["b1".to_string(), "b2".to_string()]).expect("create");
        // Designated chief not a member (data inconsistency) → first member.
        let mut hacked = g.clone();
        hacked.chief_bot_id = Some("ghost".to_string());
        assert_eq!(
            BotGroupStore::effective_chief(&hacked),
            Some("b1".to_string())
        );
    }

    #[test]
    fn add_and_remove_bots() {
        let db = open_test_db();
        let store = db.bot_groups();
        let g = store.create("Team", &["b1".to_string()]).expect("create");

        // Adding is idempotent.
        let g = store.add_bot(&g.id, "b2").expect("add").expect("exists");
        assert_eq!(g.bot_ids, vec!["b1".to_string(), "b2".to_string()]);
        let g = store.add_bot(&g.id, "b2").expect("add dup").expect("exists");
        assert_eq!(g.bot_ids.len(), 2);

        // Unknown group → None.
        assert!(store.add_bot("nope", "b1").expect("add missing").is_none());
        assert!(store.remove_bot("nope", "b1").expect("remove missing").is_none());

        // Removing a non-member is a no-op.
        let g = store.remove_bot(&g.id, "ghost").expect("remove non-member").expect("exists");
        assert_eq!(g.bot_ids.len(), 2);

        let g = store.remove_bot(&g.id, "b1").expect("remove").expect("exists");
        assert_eq!(g.bot_ids, vec!["b2".to_string()]);
        let persisted = store.get(&g.id).expect("get").expect("exists");
        assert_eq!(persisted.bot_ids, vec!["b2".to_string()]);
    }

    #[test]
    fn messages_are_ordered_and_deleted_with_group() {
        let db = open_test_db();
        let store = db.bot_groups();
        let g = store.create("Team", &["b1".to_string()]).expect("create");

        assert!(store.list_messages(&g.id).expect("list").is_empty());

        let m1 = store.add_message(&g.id, "", "user", "hello").expect("msg");
        let m2 = store.add_message(&g.id, "b1", "Helper", "hi there").expect("msg");
        assert_ne!(m1.id, m2.id);
        assert_eq!(m1.group_id, g.id);
        assert_eq!(m1.bot_name, "user");
        assert_eq!(m2.bot_id, "b1");

        let messages = store.list_messages(&g.id).expect("list");
        assert_eq!(messages.len(), 2);
        // Oldest first.
        assert_eq!(messages[0].id, m1.id);
        assert_eq!(messages[1].id, m2.id);

        // Deleting the group deletes its messages too.
        assert!(store.delete(&g.id).expect("delete"));
        assert!(store.list_messages(&g.id).expect("list after delete").is_empty());
    }

    #[test]
    fn many_groups_get_unique_ids() {
        let db = open_test_db();
        let store = db.bot_groups();
        let mut ids: Vec<String> = (0..50)
            .map(|i| store.create(&format!("g{i}"), &[]).expect("create").id)
            .collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), 50, "group ids must be unique");
    }

    #[test]
    fn reactions_toggle_and_attach_to_messages() {        let db = open_test_db();
        let store = db.bot_groups();
        let g = store.create("Team", &["b1".to_string()]).expect("create");
        let m1 = store.add_message(&g.id, "b1", "Helper", "hi").expect("msg");
        let m2 = store.add_message(&g.id, "", "user", "hello").expect("msg");

        // Toggle on.
        assert!(store.toggle_reaction(&m1.id, "👍").expect("toggle"));
        assert!(store.toggle_reaction(&m1.id, "❤️").expect("toggle"));
        // Toggle off removes.
        assert!(!store.toggle_reaction(&m1.id, "👍").expect("toggle"));

        let r = store.reactions_for_message(&m1.id).expect("reactions");
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].emoji, "❤️");
        assert_eq!(r[0].count, 1);
        assert!(r[0].reacted);

        // Attached on list.
        let messages = store.list_messages(&g.id).expect("list");
        let got: Vec<_> = messages.iter().find(|m| m.id == m1.id).unwrap().reactions.clone();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].emoji, "❤️");
        let other: Vec<_> = messages.iter().find(|m| m.id == m2.id).unwrap().reactions.clone();
        assert!(other.is_empty());

        // Deleting the group cascades reactions away.
        assert!(store.delete(&g.id).expect("delete"));
    }

    #[test]
    fn dm_crud_round_trip() {
        use crate::groups::dm::DmStatus;
        let db = open_test_db();
        let store = db.bot_groups();
        let g = store.create("Team", &["a".to_string(), "b".to_string()]).expect("create");

        assert!(store.list_dms(&g.id).expect("list").is_empty());
        assert!(store.get_dm("nope").expect("get").is_none());

        let dm = store
            .create_dm(
                Some(&g.id), "a", "Coder", "b", "Writer",
                "Write a parser for CSV files", "some context", 1, None,
            )
            .expect("create dm");
        assert!(!dm.id.is_empty());
        assert_eq!(dm.status, DmStatus::Pending);
        assert!(dm.reply.is_none());
        assert_eq!(dm.depth, 1);

        let fetched = store.get_dm(&dm.id).expect("get").expect("exists");
        assert_eq!(fetched.id, dm.id);
        assert_eq!(fetched.task, "Write a parser for CSV files");
        assert_eq!(fetched.from_bot_name, "Coder");
        assert_eq!(fetched.to_bot_name, "Writer");

        // Resolve with a reply.
        assert!(store.resolve_dm(&dm.id, Some("done it"), DmStatus::Replied).expect("resolve"));
        let fetched = store.get_dm(&dm.id).expect("get").expect("exists");
        assert_eq!(fetched.status, DmStatus::Replied);
        assert_eq!(fetched.reply.as_deref(), Some("done it"));

        // Timeout without reply.
        let dm2 = store
            .create_dm(Some(&g.id), "b", "Writer", "a", "Coder", "Review the code", "", 2, None)
            .expect("create dm2");
        assert!(store.resolve_dm(&dm2.id, None, DmStatus::Timeout).expect("resolve"));
        let fetched = store.get_dm(&dm2.id).expect("get").expect("exists");
        assert_eq!(fetched.status, DmStatus::Timeout);
        assert!(fetched.reply.is_none());

        // List is oldest-first.
        let dms = store.list_dms(&g.id).expect("list");
        assert_eq!(dms.len(), 2);
        assert_eq!(dms[0].id, dm.id);
        assert_eq!(dms[1].id, dm2.id);

        // Unknown group → empty list.
        assert!(store.list_dms("nope").expect("list missing").is_empty());

        // Deleting the group cascades DMs away.
        assert!(store.delete(&g.id).expect("delete"));
        assert!(store.list_dms(&g.id).expect("list after delete").is_empty());
    }

    #[test]
    fn global_dms_have_null_group_id() {
        let db = open_test_db();
        let store = db.bot_groups();

        // Global DM: bots share no group.
        let dm = store
            .create_dm(
                None, "a", "Coder", "c", "Helper",
                "Translate this document to English", "", 1, None,
            )
            .expect("create global dm");
        assert_eq!(dm.group_id, None);

        let fetched = store.get_dm(&dm.id).expect("get").expect("exists");
        assert_eq!(fetched.group_id, None);

        // Global inbox lists it; group lists don't.
        let inbox = store.list_global_dms().expect("inbox");
        assert_eq!(inbox.len(), 1);
        assert_eq!(inbox[0].id, dm.id);
        assert!(store.list_dms("g1").expect("group list").is_empty());
    }

    // -- last_message preview (preview-design §1.4/§7, preview-audit §3) --

    #[test]
    fn list_returns_last_message_per_group() {
        let db = open_test_db();
        let store = db.bot_groups();

        // Group with several messages.
        let g_many = store
            .create("Many", &["b1".to_string()])
            .expect("create many");
        // A brand-new group carries no preview.
        assert_eq!(g_many.last_message, None);
        store
            .add_message(&g_many.id, "", "user", "first")
            .expect("msg");
        let last_many = store
            .add_message(&g_many.id, "b1", "Helper", "second reply")
            .expect("msg");

        // Group with exactly one message.
        let g_one = store.create("One", &["b1".to_string()]).expect("create one");
        let only = store
            .add_message(&g_one.id, "b1", "Helper", "only message")
            .expect("msg");

        // Empty group.
        let g_empty = store.create("Empty", &[]).expect("create empty");

        let groups = store.list().expect("list");
        assert_eq!(groups.len(), 3);
        let by_id = |id: &str| groups.iter().find(|g| g.id == id).expect("group in list");

        let lm = by_id(&g_many.id).last_message.as_ref().expect("many preview");
        assert_eq!(lm.id, last_many.id);
        assert_eq!(lm.bot_id, "b1");
        assert_eq!(lm.bot_name, "Helper");
        assert_eq!(lm.text, "second reply");
        assert_eq!(lm.created_at, last_many.created_at);
        // Invariant §1.4: preview == last element of list_messages.
        let msgs = store.list_messages(&g_many.id).expect("messages");
        assert_eq!(lm.id, msgs.last().expect("has messages").id);

        let lm_one = by_id(&g_one.id).last_message.as_ref().expect("one preview");
        assert_eq!(lm_one.id, only.id);
        assert_eq!(lm_one.text, "only message");

        assert_eq!(by_id(&g_empty.id).last_message, None);

        // get() agrees with list() for the same group.
        let fetched = store.get(&g_many.id).expect("get").expect("exists");
        assert_eq!(
            fetched.last_message.as_ref().map(|m| &m.id),
            Some(&last_many.id)
        );
        let fetched_empty = store.get(&g_empty.id).expect("get").expect("exists");
        assert_eq!(fetched_empty.last_message, None);
    }

    #[test]
    fn last_message_tie_break_matches_list_messages() {
        // Audit §3.3 trap, proven experimentally there: ids are TEXT
        // `bmsg_<epoch>_<pid>_<counter>` with a NON-zero-padded counter
        // and `created_at` has 1-second resolution, so within the same
        // second counter 10 sorts BEFORE counter 2 lexicographically
        // ('1' < '2'). "Last" is defined by the (created_at ASC, id ASC)
        // sort of list_messages — i.e. the tail of the transcript the
        // user sees — NOT by insertion order. Insert counter 2 first
        // and counter 10 second (same created_at): the preview must be
        // counter 2, the message inserted FIRST.
        let db = open_test_db();
        let store = db.bot_groups();
        let g = store.create("Tie", &["b1".to_string()]).expect("create");
        {
            let conn = store.lock();
            let rows: [(&str, &str, &str, &str, i64); 3] = [
                ("bmsg_100_1_0", "", "user", "first", 100),
                ("bmsg_100_1_2", "bot-a", "A", "tie-counter-2", 200),
                ("bmsg_100_1_10", "bot-b", "B", "tie-counter-10-lex-smaller", 200),
            ];
            for (id, bot_id, bot_name, text, created_at) in rows {
                conn.execute(
                    "INSERT INTO bot_group_messages (id, group_id, bot_id, bot_name, text, created_at) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    rusqlite::params![id, g.id, bot_id, bot_name, text, created_at],
                )
                .expect("insert tie row");
            }
        }

        let messages = store.list_messages(&g.id).expect("list messages");
        assert_eq!(messages.len(), 3);
        // Sorted order: _0 (100), _10 (200, lex smaller), _2 (200).
        assert_eq!(messages.last().expect("has messages").id, "bmsg_100_1_2");

        let fetched = store.get(&g.id).expect("get").expect("exists");
        let lm = fetched.last_message.as_ref().expect("preview");
        assert_eq!(lm.id, "bmsg_100_1_2");
        assert_eq!(lm.id, messages.last().expect("has messages").id);
        assert_eq!(lm.text, "tie-counter-2");
        assert_eq!(lm.bot_id, "bot-a");
        assert_eq!(lm.created_at, 200);

        let listed = store.list().expect("list");
        let lg = listed.iter().find(|x| x.id == g.id).expect("in list");
        assert_eq!(
            lg.last_message.as_ref().map(|m| m.id.as_str()),
            Some("bmsg_100_1_2")
        );
    }

    #[test]
    fn last_message_follows_clear_and_new_message() {
        let db = open_test_db();
        let store = db.bot_groups();
        let g = store.create("Team", &["b1".to_string()]).expect("create");
        store
            .add_message(&g.id, "b1", "Helper", "hello")
            .expect("msg");
        assert!(store
            .get(&g.id)
            .expect("get")
            .expect("exists")
            .last_message
            .is_some());

        assert!(store.clear_messages(&g.id).expect("clear"));
        // After a clear the group survives but its preview is null again,
        // on both the get and the list path.
        let fetched = store.get(&g.id).expect("get").expect("exists");
        assert_eq!(fetched.last_message, None);
        let listed = store.list().expect("list");
        assert_eq!(listed[0].last_message, None);
        assert!(store.list_messages(&g.id).expect("messages").is_empty());

        // A new message becomes the preview.
        let fresh = store
            .add_message(&g.id, "", "user", "fresh start")
            .expect("msg");
        let fetched = store.get(&g.id).expect("get").expect("exists");
        assert_eq!(
            fetched.last_message.as_ref().map(|m| &m.id),
            Some(&fresh.id)
        );
    }
}
