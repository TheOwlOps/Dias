//! Bot groups: multi-bot chat rooms with a persisted message log.
//!
//! Tables (see `schema.sql`):
//! - `bot_groups` (`id` TEXT PK, `name` TEXT, `bot_ids` TEXT as a JSON array,
//!   `created_at` INTEGER epoch seconds)
//! - `bot_group_messages` (`id` TEXT PK, `group_id` TEXT, `bot_id` TEXT,
//!   `bot_name` TEXT, `text` TEXT, `created_at` INTEGER, plus the turn-trace
//!   columns `plan_json` / `thought` / `narration` / `is_synthesis` / `dm_id`
//!   — see [`GroupMessageMeta`])
//!
//! Deleting a group deletes its messages as well (explicitly, in the same
//! transaction — the `ON DELETE CASCADE` foreign key is a backstop).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use super::{now_unix, Result, StorageError};
use crate::groups::dm::{BotDM, DmStatus};
use crate::server::state::{BotGroup, BotGroupLastMessage, BotGroupMessage};

/// One step of a bot's plan snapshot, persisted with the message the turn
/// produced (persist-design §1.1/§2.3). Same shape as `tools::plan::PlanStep`;
/// defined here so the storage layer does not depend on the tools layer.
/// `status` is locked to the `update_plan` enum — `pending` |
/// `in_progress` | `blocked` | `done` — and normalized on the way in and
/// out (unknown values coerce to `pending`, mirroring
/// `tools::plan::normalize_steps`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupPlanStep {
    pub text: String,
    pub status: String,
    /// Why the step is blocked / could not be completed, mirroring
    /// `tools::plan::PlanStep.error` for shape parity. Absent from
    /// the serialized shape when `None`, so pre-existing snapshots
    /// serialize byte-identically.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// The persisted turn trace attached to one group message
/// (persist-design §1/§2): the final plan snapshot of the turn, the
/// reasoning tail (`thought`), the pre-tool narration segments, whether
/// this message is the chief's synthesis reply, and — for `__dm__`
/// handoff marker messages — the id of the `bot_dms` row.
///
/// Serialization follows the §1.2 omit-when-empty rule: an empty meta
/// serializes to `{}`, so a message without a trace stays byte-identical
/// to the pre-trace shape once the API layer maps these fields onto it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupMessageMeta {
    /// Final plan snapshot of the turn; empty when the turn had no plan.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plan: Vec<GroupPlanStep>,
    /// Reasoning tail (server-captured, capped upstream); `None` when empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thought: Option<String>,
    /// Pre-tool narration segments joined by the capture layer; `None`
    /// when empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub narration: Option<String>,
    /// `true` only on the chief's synthesis reply.
    #[serde(default, skip_serializing_if = "is_false")]
    pub synthesis: bool,
    /// The `bot_dms` row id; only on `__dm__` handoff marker messages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dm_id: Option<String>,
    /// The message this one replies to (threading); set on the user's
    /// threaded message and on bot replies that belong to a thread.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to_id: Option<String>,
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// Convert store plan steps to the API message's step type (the two
/// `GroupPlanStep`s are shape-identical twins, one per layer).
fn to_api_plan(steps: &[GroupPlanStep]) -> Vec<crate::server::state::GroupPlanStep> {
    steps
        .iter()
        .map(|s| crate::server::state::GroupPlanStep {
            text: s.text.clone(),
            status: s.status.clone(),
            error: s.error.clone(),
        })
        .collect()
}

/// Coerce a plan-step status to the locked `update_plan` enum
/// (persist-design §1.1): anything outside
/// `pending | in_progress | blocked | done` becomes `pending` — the same
/// coercion `tools::plan::normalize_steps` applies.
fn normalize_plan_status(status: &str) -> String {
    match status {
        "in_progress" | "blocked" | "done" => status.to_string(),
        _ => "pending".to_string(),
    }
}

/// §1.2 boundary normalization: an empty (or whitespace-only) string is
/// "absent", never a persisted value.
fn non_empty(value: Option<String>) -> Option<String> {
    value.filter(|s| !s.trim().is_empty())
}

impl GroupMessageMeta {
    /// Normalized copy for the write boundary (§1.2): empty strings become
    /// `None` and every plan step's status is coerced to the locked enum,
    /// so what lands in the columns always matches the contract.
    pub fn normalized(&self) -> Self {
        GroupMessageMeta {
            plan: self
                .plan
                .iter()
                .map(|s| GroupPlanStep {
                    text: s.text.clone(),
                    status: normalize_plan_status(&s.status),
                    error: non_empty(s.error.clone()),
                })
                .collect(),
            thought: non_empty(self.thought.clone()),
            narration: non_empty(self.narration.clone()),
            synthesis: self.synthesis,
            dm_id: non_empty(self.dm_id.clone()),
            reply_to_id: non_empty(self.reply_to_id.clone()),
        }
    }

    /// True when the meta carries no trace at all (serializes to `{}`).
    pub fn is_empty(&self) -> bool {
        self.plan.is_empty()
            && self.thought.is_none()
            && self.narration.is_none()
            && !self.synthesis
            && self.dm_id.is_none()
            && self.reply_to_id.is_none()
    }
}

/// A group message together with its persisted turn trace. The storage
/// layer's record type until the API-layer `BotGroupMessage` grows the
/// flat trace fields (persist-design §2.3a); `reactions` ride on
/// `message` exactly as before.
#[derive(Clone, Debug)]
pub struct GroupMessageRecord {
    pub message: BotGroupMessage,
    pub meta: GroupMessageMeta,
}

/// Extract the DM id from a legacy handoff marker text of the form
/// `[dm:<id>] …` (written by the DM executor into the message text).
/// Used only as the read-time fallback for rows persisted before the
/// `dm_id` column existed (persist-design §5.3) — nothing is written back.
fn dm_id_from_marker(text: &str) -> Option<String> {
    let rest = text.strip_prefix("[dm:")?;
    let end = rest.find(']')?;
    let id = &rest[..end];
    if id.is_empty() {
        None
    } else {
        Some(id.to_string())
    }
}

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
            // Column 10 is `g.hidden`, appended AFTER the last-message
            // join columns so indexes 0..=9 never shift. NULL (a SELECT
            // from before the column existed) reads as visible.
            hidden: row.get::<_, Option<i64>>(10)?.unwrap_or(0) != 0,
        })
    }

    /// Reads a full message row. Callers must SELECT the columns in this
    /// exact order: the original six first, then the five trace columns
    /// appended at indexes 6..=10 (persist-design §2.3b) so the existing
    /// indexes never shift.
    fn record_from_row(row: &rusqlite::Row) -> rusqlite::Result<GroupMessageRecord> {
        let bot_id: String = row.get(2)?;
        let text: String = row.get(4)?;
        // plan_json: NULL or unparseable → no plan (same lenient pattern
        // as `bot_ids` in group_from_row). Statuses are re-coerced to the
        // locked enum so a hand-edited / legacy value cannot leak an
        // unknown status to readers.
        let plan_json: Option<String> = row.get(6)?;
        let plan: Vec<GroupPlanStep> = plan_json
            .and_then(|j| serde_json::from_str::<Vec<GroupPlanStep>>(&j).ok())
            .unwrap_or_default()
            .iter()
            .map(|s| GroupPlanStep {
                text: s.text.clone(),
                status: normalize_plan_status(&s.status),
                error: s.error.clone(),
            })
            .collect();
        // thought / narration: NULL or empty string → None (§2.3b).
        let thought = non_empty(row.get::<_, Option<String>>(7)?);
        let narration = non_empty(row.get::<_, Option<String>>(8)?);
        let synthesis = row.get::<_, i64>(9)? != 0;
        // dm_id: the column wins; for pre-column handoff rows fall back
        // to the `[dm:<id>]` marker in the text (§5.3, read-time only).
        let dm_id = non_empty(row.get::<_, Option<String>>(10)?)
            .or_else(|| {
                if bot_id == "__dm__" {
                    dm_id_from_marker(&text)
                } else {
                    None
                }
            });
        let reply_to_id = non_empty(row.get::<_, Option<String>>(11)?);
        Ok(GroupMessageRecord {
            message: BotGroupMessage {
                id: row.get(0)?,
                group_id: row.get(1)?,
                bot_id,
                bot_name: row.get(3)?,
                text,
                created_at: row.get(5)?,
                reactions: Vec::new(),
                plan: to_api_plan(&plan),
                thought: thought.clone(),
                narration: narration.clone(),
                synthesis,
                dm_id: dm_id.clone(),
                reply_to_id: reply_to_id.clone(),
            },
            meta: GroupMessageMeta {
                plan,
                thought,
                narration,
                synthesis,
                dm_id,
                reply_to_id,
            },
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
                        hidden: false,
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

    /// `get` on an already-locked connection (A2-W2-02): membership
    /// mutations hold ONE guard across read→mutate→write, so the read
    /// half lives here as a `&Connection` helper instead of locking
    /// again through the public wrapper.
    fn get_on(conn: &Connection, id: &str) -> Result<Option<BotGroup>> {
        let mut stmt = conn.prepare(
            "SELECT g.id, g.name, g.bot_ids, g.chief_bot_id, g.created_at, \
                    lm.id, lm.bot_id, lm.bot_name, lm.text, lm.created_at, g.hidden \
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

    /// Writes a group's membership + chief back on an already-locked
    /// connection — the write half of the single-guard mutations
    /// below. Same SQL shape as before (`bot_ids` stays a JSON array).
    fn write_membership_on(conn: &Connection, group: &BotGroup) -> Result<()> {
        let json = serde_json::to_string(&group.bot_ids)?;
        conn.execute(
            "UPDATE bot_groups SET bot_ids = ?1, chief_bot_id = ?2 WHERE id = ?3",
            params![json, group.chief_bot_id, group.id],
        )?;
        Ok(())
    }

    /// Fetches one group by id, or `None` when it does not exist.
    pub fn get(&self, id: &str) -> Result<Option<BotGroup>> {
        let conn = self.lock();
        Self::get_on(&conn, id)
    }

    /// Lists all groups, oldest first.
    pub fn list(&self) -> Result<Vec<BotGroup>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT g.id, g.name, g.bot_ids, g.chief_bot_id, g.created_at, \
                    lm.id, lm.bot_id, lm.bot_name, lm.text, lm.created_at, g.hidden \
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
        // A2-W2-02: ONE connection guard across read→mutate→write
        // (the `toggle_reaction` pattern). The old shape dropped the
        // lock between `get()` and the UPDATE, so two concurrent
        // membership changes read the same stale `bot_ids` and the
        // last writer silently erased the other's change.
        let conn = self.lock();
        let mut group = match Self::get_on(&conn, group_id)? {
            Some(g) => g,
            None => return Ok(None),
        };
        if !group.bot_ids.iter().any(|b| b == bot_id) {
            group.bot_ids.push(bot_id.to_string());
            // First member becomes chief when none is set.
            if group.chief_bot_id.is_none() && group.bot_ids.len() == 1 {
                group.chief_bot_id = Some(bot_id.to_string());
            }
            Self::write_membership_on(&conn, &group)?;
        }
        Ok(Some(group))
    }

    /// Removes a bot from a group (not a member is a no-op).
    /// Returns `None` when the group does not exist.
    /// When the chief is removed, the first remaining member is promoted.
    pub fn remove_bot(&self, group_id: &str, bot_id: &str) -> Result<Option<BotGroup>> {
        // A2-W2-02: one guard across read→mutate→write, as in `add_bot`.
        let conn = self.lock();
        let mut group = match Self::get_on(&conn, group_id)? {
            Some(g) => g,
            None => return Ok(None),
        };
        if group.bot_ids.iter().any(|b| b == bot_id) {
            group.bot_ids.retain(|b| b != bot_id);
            // Chief left: promote the first remaining member (or clear).
            if group.chief_bot_id.as_deref() == Some(bot_id) {
                group.chief_bot_id = group.bot_ids.first().cloned();
            }
            Self::write_membership_on(&conn, &group)?;
        }
        Ok(Some(group))
    }

    /// Sets the chief-of-staff bot. Membership is validated under the
    /// SAME guard as the write (A2-W2-02), so a concurrent
    /// `remove_bot` cannot leave the chief pointing at a non-member:
    /// a non-member bot is refused exactly like a missing group.
    /// Returns `None` when the group does not exist OR the bot is not
    /// a member of it.
    pub fn set_chief(&self, group_id: &str, bot_id: &str) -> Result<Option<BotGroup>> {
        let conn = self.lock();
        let mut group = match Self::get_on(&conn, group_id)? {
            Some(g) => g,
            None => return Ok(None),
        };
        if !group.bot_ids.iter().any(|b| b == bot_id) {
            return Ok(None);
        }
        group.chief_bot_id = Some(bot_id.to_string());
        conn.execute(
            "UPDATE bot_groups SET chief_bot_id = ?1 WHERE id = ?2",
            params![group.chief_bot_id, group_id],
        )?;
        Ok(Some(group))
    }

    /// Sets the sidebar-hidden flag (group sunset). Read + write under
    /// ONE guard, like the membership mutations. Returns `None` when
    /// the group does not exist.
    pub fn set_hidden(&self, group_id: &str, hidden: bool) -> Result<Option<BotGroup>> {
        let conn = self.lock();
        let mut group = match Self::get_on(&conn, group_id)? {
            Some(g) => g,
            None => return Ok(None),
        };
        if group.hidden != hidden {
            conn.execute(
                "UPDATE bot_groups SET hidden = ?1 WHERE id = ?2",
                params![hidden as i64, group_id],
            )?;
            group.hidden = hidden;
        }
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

    /// Appends a message with no turn trace to a group's log — the
    /// original entry point, kept for callers that persist user messages
    /// and other trace-free rows. Equivalent to
    /// [`BotGroupStore::add_message_with_meta`] with
    /// `&GroupMessageMeta::default()`.
    pub fn add_message(
        &self,
        group_id: &str,
        bot_id: &str,
        bot_name: &str,
        text: &str,
    ) -> Result<BotGroupMessage> {
        Ok(self
            .add_message_with_meta(group_id, bot_id, bot_name, text, &GroupMessageMeta::default())?
            .message)
    }

    /// Appends a message plus its persisted turn trace (persist-design
    /// §2.3b). The meta is normalized at the boundary (§1.2): a non-empty
    /// plan is stored as `plan_json`, an empty one as NULL (never `"[]"`),
    /// empty thought/narration/dm_id strings as NULL, and `synthesis` as
    /// 0/1 in `is_synthesis`. The id is generated; a primary-key collision
    /// is retried with a fresh id.
    pub fn add_message_with_meta(
        &self,
        group_id: &str,
        bot_id: &str,
        bot_name: &str,
        text: &str,
        meta: &GroupMessageMeta,
    ) -> Result<GroupMessageRecord> {
        let meta = meta.normalized();
        let plan_json: Option<String> = if meta.plan.is_empty() {
            None
        } else {
            Some(serde_json::to_string(&meta.plan)?)
        };
        let created_at = now_unix();
        let mut last_err: Option<rusqlite::Error> = None;
        for _ in 0..5 {
            let id = message_id();
            let conn = self.lock();
            match conn.execute(
                "INSERT INTO bot_group_messages
                 (id, group_id, bot_id, bot_name, text, created_at,
                  plan_json, thought, narration, is_synthesis, dm_id, reply_to_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                params![
                    id,
                    group_id,
                    bot_id,
                    bot_name,
                    text,
                    created_at,
                    plan_json,
                    meta.thought,
                    meta.narration,
                    meta.synthesis as i64,
                    meta.dm_id,
                    meta.reply_to_id,
                ],
            ) {
                Ok(_) => {
                    return Ok(GroupMessageRecord {
                        message: BotGroupMessage {
                            id,
                            group_id: group_id.to_string(),
                            bot_id: bot_id.to_string(),
                            bot_name: bot_name.to_string(),
                            text: text.to_string(),
                            created_at,
                            reactions: Vec::new(),
                            plan: to_api_plan(&meta.plan),
                            thought: meta.thought.clone(),
                            narration: meta.narration.clone(),
                            synthesis: meta.synthesis,
                            dm_id: meta.dm_id.clone(),
                            reply_to_id: meta.reply_to_id.clone(),
                        },
                        meta: meta.clone(),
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
        Ok(self
            .list_messages_with_meta(group_id)?
            .into_iter()
            .map(|r| r.message)
            .collect())
    }

    /// All messages in a group with their persisted turn traces, oldest
    /// first (persist-design §2.3b). Reactions are attached to each
    /// record's `message` exactly as in [`BotGroupStore::list_messages`].
    pub fn list_messages_with_meta(
        &self,
        group_id: &str,
    ) -> Result<Vec<GroupMessageRecord>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT id, group_id, bot_id, bot_name, text, created_at,
                    plan_json, thought, narration, is_synthesis, dm_id, reply_to_id
             FROM bot_group_messages WHERE group_id = ?1
             ORDER BY created_at ASC, id ASC",
        )?;
        let mut records = stmt
            .query_map(params![group_id], Self::record_from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(stmt);
        // Attach reactions (single-user: every row means "reacted").
        let ids: Vec<String> = records.iter().map(|r| r.message.id.clone()).collect();
        let by_id = Self::reactions_for_locked(&conn, &ids)?;
        for r in records.iter_mut() {
            if let Some(emojis) = by_id.get(&r.message.id) {
                r.message.reactions = emojis
                    .iter()
                    .map(|e| crate::server::state::MessageReaction {
                        emoji: e.clone(),
                        count: 1,
                        reacted: true,
                    })
                    .collect();
            }
        }
        Ok(records)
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
            ack_text: row.get(13)?,
            ack_at: row.get(14)?,
            block_class: row.get(15)?,
            block_origin: row.get(16)?,
        })
    }

    /// Column list shared by every `bot_dms` SELECT — must stay in
    /// the exact order [`Self::dm_from_row`] reads.
    const DM_COLUMNS: &'static str = "id, group_id, from_bot_id, from_bot_name, to_bot_id, to_bot_name, \
        task, context, status, reply, depth, reply_to_msg_id, created_at, ack_text, ack_at, \
        block_class, block_origin";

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
                        ack_text: None,
                        ack_at: None,
                        block_class: None,
                        block_origin: None,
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

    /// Persist the refusal record of a cold DM the send-side secret
    /// shield blocked. The row is metadata ONLY: `task` / `context`
    /// are stored EMPTY (the blocked text is never written anywhere),
    /// and the only reason kept is `block_class` — the shield's
    /// store-class label, a category name that is never a secret
    /// value and never derived from one — plus `block_origin`, the
    /// cold-initiation origin (`direct` | `routine`).
    ///
    /// The row is a global DM (`group_id` NULL) at the depth the DM
    /// would have had, so it lands in the same ledger the owner
    /// reads (the DM inbox) AND counts toward the cold-DM daily
    /// caps exactly like a delivered initiation — recording the
    /// refusal must never become a way around the caps.
    #[allow(clippy::too_many_arguments)]
    pub fn create_blocked_dm(
        &self,
        from_bot_id: &str,
        from_bot_name: &str,
        to_bot_id: &str,
        to_bot_name: &str,
        depth: u8,
        block_class: &str,
        block_origin: &str,
    ) -> Result<BotDM> {
        let created_at = now_unix();
        let mut last_err: Option<rusqlite::Error> = None;
        for _ in 0..5 {
            let id = dm_id();
            let conn = self.lock();
            match conn.execute(
                "INSERT INTO bot_dms (id, group_id, from_bot_id, from_bot_name, to_bot_id, to_bot_name, task, context, reply, status, depth, reply_to_msg_id, created_at, block_class, block_origin)
                 VALUES (?1, NULL, ?2, ?3, ?4, ?5, '', '', NULL, 'blocked', ?6, NULL, ?7, ?8, ?9)",
                params![
                    id,
                    from_bot_id,
                    from_bot_name,
                    to_bot_id,
                    to_bot_name,
                    depth as i64,
                    created_at,
                    block_class,
                    block_origin
                ],
            ) {
                Ok(_) => {
                    return Ok(BotDM {
                        id,
                        group_id: None,
                        from_bot_id: from_bot_id.to_string(),
                        from_bot_name: from_bot_name.to_string(),
                        to_bot_id: to_bot_id.to_string(),
                        to_bot_name: to_bot_name.to_string(),
                        task: String::new(),
                        context: String::new(),
                        reply: None,
                        status: DmStatus::Blocked,
                        depth,
                        reply_to_msg_id: None,
                        created_at,
                        ack_text: None,
                        ack_at: None,
                        block_class: Some(block_class.to_string()),
                        block_origin: Some(block_origin.to_string()),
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

    /// Record the recipient's assignment acknowledgement on a DM
    /// row, FIRST-WRITER-WINS: the `WHERE ack_text IS NULL` guard
    /// makes the claim atomic, so exactly one ack is ever recorded
    /// per DM — across duplicate deliveries, retries, and process
    /// restarts (the record is durable in this table, not in
    /// memory). Returns `true` only for the call that recorded it;
    /// a later call keeps the FIRST text and timestamp untouched
    /// and returns `false`.
    pub fn try_record_dm_ack(
        &self,
        dm_id: &str,
        ack_text: &str,
        ack_at: i64,
    ) -> Result<bool> {
        let changed = self.lock().execute(
            "UPDATE bot_dms SET ack_text = ?1, ack_at = ?2 WHERE id = ?3 AND ack_text IS NULL",
            params![ack_text, ack_at, dm_id],
        )?;
        Ok(changed > 0)
    }

    /// Boot reconciliation sweep: every DM row still `pending` with
    /// `created_at <= cutoff` becomes `timeout`. A pending row's
    /// resolution is owned by a detached executor task; when the
    /// process dies mid-DM that task dies with it and nothing else
    /// ever resolves the row — the sender's results block only
    /// carries terminal outcomes, so the dead delegation would stay
    /// invisible forever. The cutoff is the recipient leash: a row
    /// younger than that may still legitimately be in flight (the
    /// sweep runs at boot, before any new DM exists, so in practice
    /// every pending row qualifies). Returns the rows resolved.
    pub fn resolve_stale_pending_dms(&self, cutoff: i64) -> Result<usize> {
        let changed = self.lock().execute(
            "UPDATE bot_dms SET status = 'timeout' WHERE status = 'pending' AND created_at <= ?1",
            params![cutoff],
        )?;
        Ok(changed)
    }

    /// Rewrite the text of a group's `__dm__` transcript marker for one
    /// DM (group-parity BITE 4: the marker written at DM start is
    /// enriched in place with the exchange's result when the DM
    /// completes — one trace per exchange, never a second row).
    /// Scoped to marker rows (`bot_id = '__dm__'`) carrying this
    /// `dm_id`, so a real bot message can never be rewritten through
    /// this path. Returns `false` when no such marker exists.
    pub fn update_dm_marker_text(
        &self,
        group_id: &str,
        dm_id: &str,
        new_text: &str,
    ) -> Result<bool> {
        let changed = self.lock().execute(
            "UPDATE bot_group_messages SET text = ?1 \
             WHERE group_id = ?2 AND dm_id = ?3 AND bot_id = '__dm__'",
            params![new_text, group_id, dm_id],
        )?;
        Ok(changed > 0)
    }

    /// Fetch one DM by id, or `None`.
    pub fn get_dm(&self, dm_id: &str) -> Result<Option<BotDM>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(&format!(
            "SELECT {} FROM bot_dms WHERE id = ?1",
            Self::DM_COLUMNS
        ))?;
        let mut rows = stmt.query(params![dm_id])?;
        match rows.next()? {
            Some(row) => Ok(Some(Self::dm_from_row(row)?)),
            None => Ok(None),
        }
    }

    /// All DMs in a group, oldest first.
    pub fn list_dms(&self, group_id: &str) -> Result<Vec<BotDM>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(&format!(
            "SELECT {} FROM bot_dms WHERE group_id = ?1
             ORDER BY created_at ASC, id ASC",
            Self::DM_COLUMNS
        ))?;
        let dms = stmt
            .query_map(params![group_id], Self::dm_from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(dms)
    }

    /// All global DMs (`group_id IS NULL`), oldest first — the DM inbox.
    pub fn list_global_dms(&self) -> Result<Vec<BotDM>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(&format!(
            "SELECT {} FROM bot_dms WHERE group_id IS NULL
             ORDER BY created_at ASC, id ASC",
            Self::DM_COLUMNS
        ))?;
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
    use crate::groups::dm::DmStatus;

    #[test]
    fn blocked_dm_round_trips_as_metadata_only() {
        let db = open_test_db();
        let store = db.bot_groups();

        let rec = store
            .create_blocked_dm("b1", "One", "b2", "Two", 1, "provider_key", "routine")
            .expect("create blocked");
        assert_eq!(rec.status, DmStatus::Blocked);
        assert!(rec.task.is_empty(), "blocked text is never stored");
        assert!(rec.context.is_empty());
        assert_eq!(rec.block_class.as_deref(), Some("provider_key"));
        assert_eq!(rec.block_origin.as_deref(), Some("routine"));
        assert!(rec.group_id.is_none());
        assert!(rec.reply.is_none());

        // Lands in the global inbox (and in no group listing).
        let inbox = store.list_global_dms().expect("inbox");
        assert_eq!(inbox.len(), 1);
        assert_eq!(inbox[0].id, rec.id);
        assert_eq!(inbox[0].status, DmStatus::Blocked);
        assert_eq!(inbox[0].block_class.as_deref(), Some("provider_key"));
        assert!(store.list_dms("g-any").expect("group list").is_empty());
        let fetched = store.get_dm(&rec.id).expect("get").expect("exists");
        assert_eq!(fetched.status, DmStatus::Blocked);
        assert_eq!(fetched.block_origin.as_deref(), Some("routine"));

        // The stale-pending sweep never resolves a refusal record.
        let swept = store.resolve_stale_pending_dms(i64::MAX).expect("sweep");
        assert_eq!(swept, 0);
        assert_eq!(
            store.get_dm(&rec.id).expect("get").expect("exists").status,
            DmStatus::Blocked
        );

        // A delivered DM carries no block metadata.
        let dm = store
            .create_dm(None, "b1", "One", "b2", "Two", "Clean task", "", 1, None)
            .expect("create");
        assert_eq!(dm.block_class, None);
        assert_eq!(dm.block_origin, None);
        let fetched = store.get_dm(&dm.id).expect("get").expect("exists");
        assert_eq!(fetched.block_class, None);
        assert_eq!(fetched.status, DmStatus::Pending);
    }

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
    fn hidden_flag_round_trips() {
        let db = open_test_db();
        let store = db.bot_groups();

        let g = store
            .create("Team", &["b1".to_string(), "b2".to_string()])
            .expect("create");
        assert!(!g.hidden, "groups start visible");

        let g = store.set_hidden(&g.id, true).expect("set").expect("exists");
        assert!(g.hidden);
        let fetched = store.get(&g.id).expect("get").expect("exists");
        assert!(fetched.hidden, "hidden persists across reads");
        assert!(store.list().expect("list")[0].hidden);

        let g = store.set_hidden(&g.id, false).expect("unset").expect("exists");
        assert!(!g.hidden);
        assert!(store.set_hidden("nope", true).expect("missing").is_none());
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
    fn dm_ack_is_recorded_exactly_once_first_text_wins() {
        let db = open_test_db();
        let store = db.bot_groups();
        let dm = store
            .create_dm(
                None, "a", "Coder", "b", "Writer",
                "Write a parser for CSV files", "", 1, None,
            )
            .expect("create dm");
        assert!(dm.ack_text.is_none());
        assert!(dm.ack_at.is_none());

        // First record wins.
        assert!(store
            .try_record_dm_ack(&dm.id, "Đã nhận việc từ Coder: Write a parser", 1_000)
            .expect("record ack"));
        // A re-delivery (even with different wording / a later
        // timestamp) records nothing and changes nothing.
        assert!(!store
            .try_record_dm_ack(&dm.id, "different wording", 2_000)
            .expect("record ack again"));
        let fetched = store.get_dm(&dm.id).expect("get").expect("exists");
        assert_eq!(
            fetched.ack_text.as_deref(),
            Some("Đã nhận việc từ Coder: Write a parser")
        );
        assert_eq!(fetched.ack_at, Some(1_000));
        // Unknown DM records nothing.
        assert!(!store
            .try_record_dm_ack("nope", "ack", 3_000)
            .expect("record ack unknown"));
    }

    #[test]
    fn dm_ack_survives_a_reopen_so_a_restart_cannot_re_ack() {
        use crate::storage::Storage;
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("dias.db");
        let dm_id = {
            let storage = Storage::open(&db_path).expect("open");
            let store = storage.bot_groups();
            let dm = store
                .create_dm(
                    None, "a", "Coder", "b", "Writer",
                    "Write a parser for CSV files", "", 1, None,
                )
                .expect("create dm");
            assert!(store
                .try_record_dm_ack(&dm.id, "first ack text", 1_000)
                .expect("record ack"));
            dm.id
        };
        // Simulated restart: a brand-new Storage over the same file.
        let storage = Storage::open(&db_path).expect("reopen");
        let store = storage.bot_groups();
        assert!(!store
            .try_record_dm_ack(&dm_id, "second ack after restart", 2_000)
            .expect("record ack after restart"));
        let fetched = store.get_dm(&dm_id).expect("get").expect("exists");
        assert_eq!(fetched.ack_text.as_deref(), Some("first ack text"));
        assert_eq!(fetched.ack_at, Some(1_000));
    }

    #[test]
    fn dm_marker_text_update_is_scoped_to_the_marker_row() {
        use super::GroupMessageMeta;
        let db = open_test_db();
        let store = db.bot_groups();
        let g = store
            .create("Team", &["b1".to_string(), "b2".to_string()])
            .expect("create");
        // A real bot message that happens to carry a dm_id-shaped
        // meta must never be rewritten through the marker path.
        let real_meta = GroupMessageMeta {
            dm_id: Some("bdm_x".to_string()),
            ..Default::default()
        };
        store
            .add_message_with_meta(&g.id, "b1", "One", "real reply", &real_meta)
            .expect("add real");
        let marker_meta = GroupMessageMeta {
            dm_id: Some("bdm_x".to_string()),
            ..Default::default()
        };
        store
            .add_message_with_meta(
                &g.id,
                "__dm__",
                "🤖 One → Two",
                "[dm:bdm_x] 💬 Private DM (depth 1): task",
                &marker_meta,
            )
            .expect("add marker");

        assert!(store
            .update_dm_marker_text(&g.id, "bdm_x", "[dm:bdm_x] enriched")
            .expect("update"));
        let messages = store.list_messages(&g.id).expect("list");
        assert_eq!(messages.len(), 2, "update must not add a row");
        assert_eq!(messages[0].text, "real reply", "real message untouched");
        assert_eq!(messages[1].text, "[dm:bdm_x] enriched");
        // Unknown dm id / group → false, nothing written.
        assert!(!store
            .update_dm_marker_text(&g.id, "bdm_nope", "x")
            .expect("update missing dm"));
        assert!(!store
            .update_dm_marker_text("nope", "bdm_x", "x")
            .expect("update missing group"));
    }

    #[test]
    fn message_meta_round_trip_full() {
        use super::{GroupMessageMeta, GroupPlanStep};
        let db = open_test_db();
        let store = db.bot_groups();
        let g = store
            .create("Team", &["b1".to_string(), "b2".to_string()])
            .expect("create");

        let meta = GroupMessageMeta {
            plan: vec![
                GroupPlanStep {
                    text: "Đọc file X".to_string(),
                    status: "done".to_string(),
                    error: None,
                },
                GroupPlanStep {
                    text: "Viết test".to_string(),
                    status: "in_progress".to_string(),
                    error: None,
                },
            ],
            thought: Some("đuôi reasoning của lượt".to_string()),
            narration: Some("Đoạn mở đầu trước tool 1\n\nĐoạn trước tool 2".to_string()),
            synthesis: true,
            dm_id: None,
            reply_to_id: None,
        };
        let written = store
            .add_message_with_meta(&g.id, "b1", "Chief", "Câu tổng hợp", &meta)
            .expect("add with meta");
        // The returned record carries the meta that was persisted.
        assert_eq!(written.meta, meta);
        assert_eq!(written.message.text, "Câu tổng hợp");

        // A handoff marker message carries only dm_id.
        let handoff_meta = GroupMessageMeta {
            dm_id: Some("bdm_1_2_3".to_string()),
            ..Default::default()
        };
        store
            .add_message_with_meta(
                &g.id,
                "__dm__",
                "🤖 Chief → EvalB",
                "[dm:bdm_1_2_3] 💬 Private DM (depth 1): việc riêng",
                &handoff_meta,
            )
            .expect("add handoff");

        let records = store.list_messages_with_meta(&g.id).expect("list with meta");
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].meta, meta);
        assert_eq!(records[0].meta.plan.len(), 2);
        assert_eq!(records[0].meta.plan[1].status, "in_progress");
        assert!(records[0].meta.synthesis);
        assert_eq!(records[1].meta, handoff_meta);
        assert_eq!(records[1].meta.dm_id.as_deref(), Some("bdm_1_2_3"));
        // list_messages (trace-free view) still returns both messages.
        assert_eq!(store.list_messages(&g.id).expect("list").len(), 2);
    }

    #[test]
    fn message_without_meta_reads_back_empty() {
        use super::GroupMessageMeta;
        let db = open_test_db();
        let store = db.bot_groups();
        let g = store.create("Team", &["b1".to_string()]).expect("create");

        // Written through the original trace-free entry point…
        store
            .add_message(&g.id, "b1", "Bot One", "hello")
            .expect("add plain");
        // …and through the meta entry point with a default meta.
        store
            .add_message_with_meta(
                &g.id,
                "",
                "You",
                "hi team",
                &GroupMessageMeta::default(),
            )
            .expect("add default meta");

        let records = store.list_messages_with_meta(&g.id).expect("list with meta");
        assert_eq!(records.len(), 2);
        for r in &records {
            assert!(r.meta.is_empty(), "meta must be empty, got {:?}", r.meta);
            assert_eq!(r.meta, GroupMessageMeta::default());
        }
    }

    #[test]
    fn message_meta_is_normalized_at_the_write_boundary() {
        use super::{GroupMessageMeta, GroupPlanStep};
        let db = open_test_db();
        let store = db.bot_groups();
        let g = store.create("Team", &["b1".to_string()]).expect("create");

        // Empty/blank strings must persist as absent (§1.2) and an
        // out-of-enum plan status must coerce to `pending` (mirror of
        // tools::plan::normalize_steps).
        let meta = GroupMessageMeta {
            plan: vec![GroupPlanStep {
                text: "Bước lạ".to_string(),
                status: "bogus".to_string(),
                error: None,
            }],
            thought: Some(String::new()),
            narration: Some("   ".to_string()),
            synthesis: false,
            dm_id: Some(String::new()),
            reply_to_id: None,
        };
        store
            .add_message_with_meta(&g.id, "b1", "Bot One", "reply", &meta)
            .expect("add");

        let records = store.list_messages_with_meta(&g.id).expect("list");
        assert_eq!(records.len(), 1);
        let got = &records[0].meta;
        assert_eq!(got.thought, None);
        assert_eq!(got.narration, None);
        assert_eq!(got.dm_id, None);
        assert!(!got.synthesis);
        assert_eq!(got.plan.len(), 1);
        assert_eq!(got.plan[0].status, "pending");
    }

    #[test]
    fn meta_serde_omits_empty_fields() {
        use super::{GroupMessageMeta, GroupPlanStep};
        // §1.2: empty meta serializes to nothing at all.
        assert_eq!(
            serde_json::to_string(&GroupMessageMeta::default()).expect("ser default"),
            "{}"
        );
        let meta = GroupMessageMeta {
            plan: vec![GroupPlanStep {
                text: "Đọc file X".to_string(),
                status: "blocked".to_string(),
                error: None,
            }],
            thought: Some("t".to_string()),
            narration: Some("n".to_string()),
            synthesis: true,
            dm_id: Some("bdm_x".to_string()),
            reply_to_id: None,
        };
        let v: serde_json::Value =
            serde_json::from_str(&serde_json::to_string(&meta).expect("ser full")).expect("parse");
        assert_eq!(v["plan"][0]["text"], "Đọc file X");
        assert_eq!(v["plan"][0]["status"], "blocked");
        assert_eq!(v["thought"], "t");
        assert_eq!(v["narration"], "n");
        assert_eq!(v["synthesis"], true);
        assert_eq!(v["dm_id"], "bdm_x");
        // And it deserializes back to the same value.
        let back: GroupMessageMeta = serde_json::from_value(v).expect("de full");
        assert_eq!(back, meta);
    }

    #[test]
    fn migration_adds_trace_columns_to_old_db() {
        use super::{GroupMessageMeta, GroupPlanStep};
        use crate::storage::Storage;
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("dias.db");

        // A database from before the trace columns (and before
        // chief_bot_id): only the original six message columns exist.
        {
            let conn = rusqlite::Connection::open(&db_path).expect("raw open");
            conn.execute_batch(
                "CREATE TABLE bot_groups (
                     id TEXT PRIMARY KEY, name TEXT NOT NULL,
                     bot_ids TEXT NOT NULL DEFAULT '[]',
                     created_at INTEGER NOT NULL);
                 CREATE TABLE bot_group_messages (
                     id TEXT PRIMARY KEY, group_id TEXT NOT NULL,
                     bot_id TEXT NOT NULL DEFAULT '',
                     bot_name TEXT NOT NULL DEFAULT '',
                     text TEXT NOT NULL DEFAULT '',
                     created_at INTEGER NOT NULL,
                     FOREIGN KEY (group_id) REFERENCES bot_groups(id)
                         ON DELETE CASCADE);
                 INSERT INTO bot_groups VALUES ('g_old', 'Team', '[\"b1\"]', 1000);
                 INSERT INTO bot_group_messages
                     VALUES ('m_old', 'g_old', 'b1', 'Bot One', 'hello from before', 1001);
                 INSERT INTO bot_group_messages
                     VALUES ('m_dm', 'g_old', '__dm__', 'A to B',
                             '[dm:bdm_legacy_42] 💬 Private DM (depth 1): do thing', 1002);",
            )
            .expect("seed old schema");
        }

        // Opening through Storage::open runs the additive migration.
        let storage = Storage::open(&db_path).expect("open migrated db");
        let store = storage.bot_groups();
        let records = store
            .list_messages_with_meta("g_old")
            .expect("list migrated rows");
        assert_eq!(records.len(), 2);
        // Old plain row: meta reads back empty.
        assert_eq!(records[0].message.id, "m_old");
        assert_eq!(records[0].message.text, "hello from before");
        assert!(records[0].meta.is_empty());
        // Old handoff row: dm_id column is NULL, so the [dm:<id>] marker
        // fallback (§5.3) supplies it at read time.
        assert_eq!(records[1].message.id, "m_dm");
        assert_eq!(records[1].meta.dm_id.as_deref(), Some("bdm_legacy_42"));
        assert!(records[1].meta.plan.is_empty());
        assert!(!records[1].meta.synthesis);

        // New writes with meta work on the migrated database.
        let meta = GroupMessageMeta {
            plan: vec![GroupPlanStep {
                text: "Bước 1".to_string(),
                status: "done".to_string(),
                error: None,
            }],
            thought: Some("nghĩ".to_string()),
            narration: None,
            synthesis: true,
            dm_id: None,
            reply_to_id: None,
        };
        store
            .add_message_with_meta("g_old", "b1", "Bot One", "sau migration", &meta)
            .expect("add after migration");
        let records = store
            .list_messages_with_meta("g_old")
            .expect("list after add");
        assert_eq!(records.len(), 3);
        assert_eq!(records[2].meta, meta);
        drop(storage);

        // The five columns are physically present…
        {
            let conn = rusqlite::Connection::open(&db_path).expect("raw reopen");
            let mut stmt = conn
                .prepare("PRAGMA table_info(bot_group_messages)")
                .expect("pragma");
            let cols = stmt
                .query_map([], |row| row.get::<_, String>(1))
                .expect("query_map")
                .collect::<rusqlite::Result<Vec<_>>>()
                .expect("collect cols");
            for want in ["plan_json", "thought", "narration", "is_synthesis", "dm_id"] {
                assert!(cols.iter().any(|c| c == want), "missing column {want}: {cols:?}");
            }
        }
        // …and reopening (migration runs again) is idempotent.
        let storage = Storage::open(&db_path).expect("reopen");
        assert_eq!(
            storage
                .bot_groups()
                .list_messages_with_meta("g_old")
                .expect("list reopened")
                .len(),
            3
        );
    }

    #[test]
    fn corrupt_plan_json_and_empty_strings_read_leniently() {
        use crate::storage::Storage;
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("dias.db");
        {
            let storage = Storage::open(&db_path).expect("open");
            let g = storage
                .bot_groups()
                .create("Team", &["b1".to_string()])
                .expect("create");
            // Hand-corrupt one row straight in SQL: unparseable plan,
            // empty-string trace fields (§2.3b read rules).
            storage
                .bot_groups()
                .add_message(&g.id, "b1", "Bot One", "sẽ bị sửa tay")
                .expect("add");
            let conn = rusqlite::Connection::open(&db_path).expect("raw open");
            conn.execute(
                "UPDATE bot_group_messages SET plan_json = 'not-json{', thought = '', narration = ''",
                [],
            )
            .expect("corrupt row");
            let records = storage
                .bot_groups()
                .list_messages_with_meta(&g.id)
                .expect("list corrupted");
            assert_eq!(records.len(), 1);
            assert!(records[0].meta.plan.is_empty());
            assert_eq!(records[0].meta.thought, None);
            assert_eq!(records[0].meta.narration, None);
        }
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

    // -- A2-W2-02: membership/chief read-modify-write must hold one
    // guard. These tests bind only to the pre-fix store surface, so
    // they compile — and fail — on the base code.

    #[test]
    fn w2_02_parallel_add_bot_keeps_every_member() {
        use std::sync::{Arc, Barrier};
        use std::thread;
        // 10 fresh-state iterations: 12 barrier-released threads each
        // add a distinct bot to the SAME group; the final membership
        // must be exactly the union of all additions.
        for iter in 0..10 {
            let db = Arc::new(open_test_db());
            let g = db.bot_groups().create("Team", &[]).expect("create");
            let barrier = Arc::new(Barrier::new(12));
            let mut handles = Vec::new();
            for t in 0..12 {
                let s = Arc::clone(&db);
                let b = Arc::clone(&barrier);
                let gid = g.id.clone();
                handles.push(thread::spawn(move || {
                    b.wait();
                    s.bot_groups()
                        .add_bot(&gid, &format!("bot-{t}"))
                        .expect("add")
                        .expect("group exists");
                }));
            }
            for h in handles {
                h.join().expect("adder thread");
            }
            let fetched = db
                .bot_groups()
                .get(&g.id)
                .expect("get")
                .expect("group exists");
            let mut got = fetched.bot_ids.clone();
            got.sort();
            let mut want: Vec<String> = (0..12).map(|t| format!("bot-{t}")).collect();
            want.sort();
            assert_eq!(got, want, "iteration {iter}: membership additions were lost");
            // The chief (auto-assigned to the first member) is a member.
            let chief = fetched.chief_bot_id.clone().expect("chief assigned");
            assert!(
                fetched.bot_ids.iter().any(|b| b == &chief),
                "iteration {iter}: chief {chief} is not a member"
            );
        }
    }

    #[test]
    fn w2_02_set_chief_remove_bot_interleave_keeps_chief_member() {
        use std::sync::{Arc, Barrier};
        use std::thread;
        // 10 fresh-state iterations: removing bot "b" races setting
        // "b" as chief. Whichever lands last, the persisted chief
        // must never point at the removed (non-member) bot.
        for iter in 0..10 {
            let db = Arc::new(open_test_db());
            let g = db
                .bot_groups()
                .create("Team", &["a".to_string(), "b".to_string(), "c".to_string()])
                .expect("create");
            let barrier = Arc::new(Barrier::new(2));
            let s1 = Arc::clone(&db);
            let b1 = Arc::clone(&barrier);
            let gid1 = g.id.clone();
            let remover = thread::spawn(move || {
                b1.wait();
                s1.bot_groups().remove_bot(&gid1, "b").expect("remove");
            });
            let s2 = Arc::clone(&db);
            let gid2 = g.id.clone();
            let setter = thread::spawn(move || {
                barrier.wait();
                s2.bot_groups().set_chief(&gid2, "b").expect("set chief");
            });
            remover.join().expect("remover thread");
            setter.join().expect("setter thread");
            let fetched = db
                .bot_groups()
                .get(&g.id)
                .expect("get")
                .expect("group exists");
            assert!(
                !fetched.bot_ids.iter().any(|b| b == "b"),
                "iteration {iter}: removed bot is still a member"
            );
            assert_ne!(
                fetched.chief_bot_id.as_deref(),
                Some("b"),
                "iteration {iter}: chief points at a removed bot"
            );
            if let Some(chief) = &fetched.chief_bot_id {
                assert!(
                    fetched.bot_ids.iter().any(|b| b == chief),
                    "iteration {iter}: chief {chief} is not a member"
                );
            }
        }
    }
}
