//! User-defined custom bots (Grok-style).
//!
//! Every bot is "active" (available/online) by default. The `active` column
//! is a legacy availability flag: [`BotStore::create`] inserts new bots as
//! active, and [`BotStore::set_active`] only ever turns the flag on for one
//! bot without touching the others. It is NOT a "currently selected" marker —
//! bot selection is purely client-side (localStorage + UI state).

use super::Result;
use rusqlite::{params, Connection};
use std::sync::Mutex;

/// A custom bot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bot {
    /// Unique bot id.
    pub id: String,
    pub name: String,
    pub system_prompt: String,
    pub model: String,
    pub provider: String,
    pub active: bool,
}

/// Fields required to create a bot.
#[derive(Debug, Clone)]
pub struct NewBot {
    pub id: String,
    pub name: String,
    pub system_prompt: String,
    pub model: String,
    pub provider: String,
}

/// Patch for [`BotStore::update`]: every `Some` field is written, `None`
/// fields are left untouched.
#[derive(Debug, Clone, Default)]
pub struct BotPatch {
    pub name: Option<String>,
    pub system_prompt: Option<String>,
    pub model: Option<String>,
    pub provider: Option<String>,
}

/// CRUD access to the `bots` table.
///
/// Borrows the shared [`Mutex<Connection>`] from [`super::Storage`].
pub struct BotStore<'a> {
    conn: &'a Mutex<Connection>,
}

/// Column list shared by every bots SELECT — keep in sync with
/// [`BotStore::bot_from_row`].
const BOT_COLUMNS: &str = "id, name, system_prompt, model, provider, active";

impl<'a> BotStore<'a> {
    pub(crate) fn new(conn: &'a Mutex<Connection>) -> Self {
        BotStore { conn }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn bot_from_row(row: &rusqlite::Row) -> rusqlite::Result<Bot> {
        let active: i64 = row.get(5)?;
        Ok(Bot {
            id: row.get(0)?,
            name: row.get(1)?,
            system_prompt: row.get(2)?,
            model: row.get(3)?,
            provider: row.get(4)?,
            active: active != 0,
        })
    }

    fn exists(&self, conn: &Connection, id: &str) -> Result<bool> {
        Self::exists_on(conn, id)
    }

    fn exists_on(conn: &Connection, id: &str) -> Result<bool> {
        let found: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM bots WHERE id = ?1)",
            params![id],
            |row| row.get(0),
        )?;
        Ok(found)
    }

    /// `create` on an already-locked (or transacting) connection —
    /// the one SQL implementation shared by the locking wrapper and
    /// by the transactional bot create/update/delete path in
    /// `server_storage.rs` (A2-W2-04), so the two can never drift.
    pub(crate) fn create_on(conn: &Connection, bot: &NewBot) -> Result<Bot> {
        conn.execute(
            "INSERT INTO bots (id, name, system_prompt, model, provider, active)
             VALUES (?1, ?2, ?3, ?4, ?5, 1)",
            params![bot.id, bot.name, bot.system_prompt, bot.model, bot.provider],
        )?;
        Ok(Bot {
            id: bot.id.clone(),
            name: bot.name.clone(),
            system_prompt: bot.system_prompt.clone(),
            model: bot.model.clone(),
            provider: bot.provider.clone(),
            active: true,
        })
    }

    /// `get` on an already-locked (or transacting) connection.
    pub(crate) fn get_on(conn: &Connection, id: &str) -> Result<Option<Bot>> {
        let sql = format!("SELECT {BOT_COLUMNS} FROM bots WHERE id = ?1");
        let mut stmt = conn.prepare(&sql)?;
        let mut rows = stmt.query(params![id])?;
        match rows.next()? {
            Some(row) => Ok(Some(Self::bot_from_row(row)?)),
            None => Ok(None),
        }
    }

    /// `update` on an already-locked (or transacting) connection.
    pub(crate) fn update_on(conn: &Connection, id: &str, patch: &BotPatch) -> Result<bool> {
        if !Self::exists_on(conn, id)? {
            return Ok(false);
        }
        // Single UPDATE with a dynamic SET clause — one round-trip instead
        // of up to four.
        let mut sets: Vec<&str> = Vec::new();
        let mut args: Vec<&dyn rusqlite::ToSql> = Vec::new();
        if let Some(name) = &patch.name {
            sets.push("name = ?");
            args.push(name);
        }
        if let Some(system_prompt) = &patch.system_prompt {
            sets.push("system_prompt = ?");
            args.push(system_prompt);
        }
        if let Some(model) = &patch.model {
            sets.push("model = ?");
            args.push(model);
        }
        if let Some(provider) = &patch.provider {
            sets.push("provider = ?");
            args.push(provider);
        }
        if sets.is_empty() {
            return Ok(true);
        }
        args.push(&id);
        let sql = format!("UPDATE bots SET {} WHERE id = ?", sets.join(", "));
        conn.execute(&sql, args.as_slice())?;
        Ok(true)
    }

    /// `delete` on an already-locked (or transacting) connection.
    pub(crate) fn delete_on(conn: &Connection, id: &str) -> Result<bool> {
        let changed = conn.execute("DELETE FROM bots WHERE id = ?1", params![id])?;
        Ok(changed > 0)
    }

    /// Creates a bot. New bots start active (online). Fails on duplicate id.
    pub fn create(&self, bot: &NewBot) -> Result<Bot> {
        let conn = self.lock();
        Self::create_on(&conn, bot)
    }

    /// Fetches one bot by id, or `None` when it does not exist.
    pub fn get(&self, id: &str) -> Result<Option<Bot>> {
        let conn = self.lock();
        Self::get_on(&conn, id)
    }

    /// Lists all bots, ordered by name.
    pub fn list(&self) -> Result<Vec<Bot>> {
        let conn = self.lock();
        let sql = format!("SELECT {BOT_COLUMNS} FROM bots ORDER BY name ASC, id ASC");
        let mut stmt = conn.prepare(&sql)?;
        let bots = stmt
            .query_map([], Self::bot_from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(bots)
    }

    /// Applies a [`BotPatch`]. Returns `false` when the id does not exist.
    pub fn update(&self, id: &str, patch: &BotPatch) -> Result<bool> {
        let conn = self.lock();
        Self::update_on(&conn, id, patch)
    }

    /// Deletes a bot. Returns `false` when the id does not exist.
    pub fn delete(&self, id: &str) -> Result<bool> {
        let conn = self.lock();
        Self::delete_on(&conn, id)
    }

    /// Marks a bot active (available). Never deactivates other bots — every
    /// bot stays online. Returns `false` (changing nothing) when the id does
    /// not exist.
    pub fn set_active(&self, id: &str) -> Result<bool> {
        let conn = self.lock();
        if !self.exists(&conn, id)? {
            return Ok(false);
        }
        conn.execute("UPDATE bots SET active = 1 WHERE id = ?1", params![id])?;
        Ok(true)
    }

    /// One of the active bots (arbitrary pick), if any exist.
    /// Kept for API compatibility; selection is client-side.
    pub fn active(&self) -> Result<Option<Bot>> {
        let conn = self.lock();
        let sql = format!("SELECT {BOT_COLUMNS} FROM bots WHERE active != 0 LIMIT 1");
        let mut stmt = conn.prepare(&sql)?;
        let mut rows = stmt.query([])?;
        match rows.next()? {
            Some(row) => Ok(Some(Self::bot_from_row(row)?)),
            None => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::open_test_db;
    use super::*;

    fn new_bot(id: &str, name: &str) -> NewBot {
        NewBot {
            id: id.to_string(),
            name: name.to_string(),
            system_prompt: "You are helpful.".to_string(),
            model: "gpt-4o".to_string(),
            provider: "openai".to_string(),
        }
    }

    #[test]
    fn bot_crud_round_trip() {
        let db = open_test_db();
        let store = db.bots();

        let created = store.create(&new_bot("b1", "Helper")).expect("create");
        assert!(created.active);
        assert_eq!(created.system_prompt, "You are helpful.");

        let fetched = store.get("b1").expect("get").expect("exists");
        assert_eq!(fetched, created);
        assert!(store.get("nope").expect("get").is_none());

        let patch = BotPatch {
            name: Some("Super Helper".to_string()),
            model: Some("gpt-4o-mini".to_string()),
            ..Default::default()
        };
        assert!(store.update("b1", &patch).expect("update"));
        let updated = store.get("b1").expect("get").expect("exists");
        assert_eq!(updated.name, "Super Helper");
        assert_eq!(updated.model, "gpt-4o-mini");
        // Untouched fields keep their values.
        assert_eq!(updated.system_prompt, "You are helpful.");
        assert_eq!(updated.provider, "openai");

        assert!(!store.update("nope", &patch).expect("update missing"));

        assert!(store.delete("b1").expect("delete"));
        assert!(store.get("b1").expect("get").is_none());
        assert!(!store.delete("b1").expect("delete again"));
    }

    #[test]
    fn all_bots_stay_active() {
        let db = open_test_db();
        let store = db.bots();

        // New bots are active (online) immediately.
        store.create(&new_bot("b1", "One")).expect("create");
        store.create(&new_bot("b2", "Two")).expect("create");
        assert!(store.get("b1").expect("get").expect("exists").active);
        assert!(store.get("b2").expect("get").expect("exists").active);

        // set_active only ensures the target is active — it never
        // deactivates the others.
        assert!(store.set_active("b1").expect("set active"));
        assert!(store.get("b1").expect("get").expect("exists").active);
        assert!(store.get("b2").expect("get").expect("exists").active);

        assert!(store.set_active("b2").expect("set active"));
        assert!(store.get("b1").expect("get").expect("exists").active);
        assert!(store.get("b2").expect("get").expect("exists").active);

        // Unknown id changes nothing.
        assert!(!store.set_active("ghost").expect("set active missing"));

        // Deleting a bot doesn't affect the others.
        assert!(store.delete("b2").expect("delete"));
        assert!(store.get("b1").expect("get").expect("exists").active);
    }

    #[test]
    fn list_orders_by_name() {
        let db = open_test_db();
        let store = db.bots();
        store.create(&new_bot("b2", "Zed")).expect("create");
        store.create(&new_bot("b1", "Alpha")).expect("create");
        let names: Vec<String> = store.list().expect("list").into_iter().map(|b| b.name).collect();
        assert_eq!(names, vec!["Alpha".to_string(), "Zed".to_string()]);
    }

    #[test]
    fn duplicate_bot_id_fails() {
        let db = open_test_db();
        let store = db.bots();
        store.create(&new_bot("b1", "One")).expect("create");
        assert!(store.create(&new_bot("b1", "Uno")).is_err());
    }
}
