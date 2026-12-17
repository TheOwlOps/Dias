//! Generic key-value store.
//!
//! Namespaced by key prefix, by convention:
//!
//! - `marketplace.installed.<plugin_id>` — installed marketplace items
//! - `groups.policy.<group_id>` — group policy JSON
//! - `groups.muted.<group_id>` — group mute flag (`"1"` / `"0"`)
//! - `settings.*` — app settings
//! - `settings.user_location` — the USER's own stated location/address
//!   (see [`USER_LOCATION_KEY`]); user-level, shared by every bot
//! - `provider.active` — id of the active provider

use super::Result;
use rusqlite::{params, Connection};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::sync::Mutex;

/// kv key holding the user's own location: the address text the user
/// stated as where they are / live (e.g. "123 Nguyễn Huệ, Quận 1,
/// TP.HCM"). ONE value for the whole install — it describes the USER,
/// not any bot, so every bot reads the same value. Absent key = the
/// user has never stated a location. Written by the
/// `set_user_location` tool when the user states their location in
/// conversation (the desktop's manual location field and its
/// `GET|PUT /api/settings/user-location` route were removed
/// 2026-11-07 — location is obtained directly in code via the
/// auto-detection cascade, and a stated value is honored from the
/// conversational write path only); read on every turn by
/// `resolve_bot_context`.
pub const USER_LOCATION_KEY: &str = "settings.user_location";

/// kv key holding the attention-economy policy for background
/// work (IDEA 3): JSON `{enabled, max_chars, channels}` — see
/// `server::attention::AttentionConfig`. Absent key = the pinned
/// defaults (enabled, 2 000-char cap). Owner-API only
/// (`GET|PUT /api/settings/attention`); no bot tool names it.
pub const ATTENTION_ECONOMY_KEY: &str = "settings.attention_economy";
/// kv key of the Initiative-lite global default (JSON
/// `server::initiative::InitiativeConfig`).
pub const INITIATIVE_KEY: &str = "settings.initiative";
/// kv key of the Proactive Messages global config (JSON
/// `server::proactive::ProactiveConfig`).
pub const PROACTIVE_KEY: &str = "settings.proactive";

/// kv key holding the roster's Primary Bot designation: the bot id
/// of the one bot the owner picked as the team's main point of
/// contact (Primary Bot design §3.1). Absent key = no primary, the
/// feature is fully off. Owner-API only (`PUT|DELETE
/// /api/bots/{id}/primary`); no bot tool names it, and deleting the
/// designated bot clears the key (see `SqliteStorage::delete_bot`).
pub const PRIMARY_BOT_ID_KEY: &str = "roster.primary_bot_id";

/// kv key holding the AUTO-detected user location record (JSON, see
/// [`UserLocationAuto`]): where the user's machine detected itself —
/// via the OS (reported by the desktop shell), the bot browser's
/// geolocation, or a coarse IP lookup. This never replaces the
/// user-stated location ([`USER_LOCATION_KEY`]): a stated location
/// always wins, and the auto record is only an anchor with labeled
/// provenance/accuracy. Absent key = never auto-detected.
pub const USER_LOCATION_AUTO_KEY: &str = "settings.user_location_auto";

/// kv key holding the on/off flag for automatic location detection:
/// `"1"` / `"0"`. ABSENT = enabled (detection is on unless the user
/// explicitly turned it off in Settings).
pub const USER_LOCATION_AUTO_ENABLED_KEY: &str = "settings.user_location_auto_enabled";

/// The three provenance values a [`UserLocationAuto`] record may carry.
pub const USER_LOCATION_AUTO_SOURCES: [&str; 3] = ["auto-os", "auto-browser", "auto-ip"];

/// One auto-detected user location. Stored as JSON under
/// [`USER_LOCATION_AUTO_KEY`] via `set_json`/`get_json`.
///
/// `label` is a human place label (reverse-geocoded or IP-derived);
/// `lat`/`lon` are WGS84 degrees when the source produced
/// coordinates; `accuracy_label` is the honesty label the model must
/// repeat (e.g. "coarse (city-level, from IP — not a street
/// address)"); `detected_at` is unix seconds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UserLocationAuto {
    pub label: Option<String>,
    pub lat: Option<f64>,
    pub lon: Option<f64>,
    /// One of [`USER_LOCATION_AUTO_SOURCES`].
    pub source: String,
    pub accuracy_m: Option<f64>,
    pub accuracy_label: String,
    pub detected_at: i64,
}

impl UserLocationAuto {
    /// The display anchor: the label when present, else the
    /// coordinates as "lat, lon", else an empty string.
    pub fn display_label(&self) -> String {
        if let Some(label) = self.label.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
            return label.to_string();
        }
        match (self.lat, self.lon) {
            (Some(lat), Some(lon)) => format!("{lat:.5}, {lon:.5}"),
            _ => String::new(),
        }
    }
}

/// CRUD access to the `kv` table, plus JSON helpers.
///
/// Borrows the shared [`Mutex<Connection>`] from [`super::Storage`].
pub struct KvStore<'a> {
    conn: &'a Mutex<Connection>,
}

impl<'a> KvStore<'a> {
    pub(crate) fn new(conn: &'a Mutex<Connection>) -> Self {
        KvStore { conn }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// `get` on an already-locked (or transacting) connection — the one
    /// SQL implementation shared by the locking wrapper below and by
    /// callers that hold the connection for a wider atomic operation.
    pub(crate) fn get_on(conn: &Connection, key: &str) -> Result<Option<String>> {
        let mut stmt = conn.prepare("SELECT value FROM kv WHERE key = ?1")?;
        let mut rows = stmt.query(params![key])?;
        match rows.next()? {
            Some(row) => Ok(Some(row.get(0)?)),
            None => Ok(None),
        }
    }

    /// `set` on an already-locked (or transacting) connection.
    pub(crate) fn set_on(conn: &Connection, key: &str, value: &str) -> Result<()> {
        conn.execute(
            "INSERT INTO kv (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    /// `delete` on an already-locked (or transacting) connection.
    pub(crate) fn delete_on(conn: &Connection, key: &str) -> Result<bool> {
        let changed = conn.execute("DELETE FROM kv WHERE key = ?1", params![key])?;
        Ok(changed > 0)
    }

    /// Reads a value, or `None` when the key is absent.
    pub fn get(&self, key: &str) -> Result<Option<String>> {
        let conn = self.lock();
        Self::get_on(&conn, key)
    }

    /// Inserts or replaces a value.
    pub fn set(&self, key: &str, value: &str) -> Result<()> {
        let conn = self.lock();
        Self::set_on(&conn, key, value)
    }

    /// Deletes a key. Returns `false` when the key is absent.
    pub fn delete(&self, key: &str) -> Result<bool> {
        let conn = self.lock();
        Self::delete_on(&conn, key)
    }

    /// Atomic read-modify-write of one raw value under a SINGLE lock
    /// acquisition (A2-W2-01/W2-03): the closure sees the current value
    /// and returns `(replacement, output)` — a `None` replacement leaves
    /// the stored value untouched, so a closure can decline to write.
    /// Because the shared connection mutex is held across the whole
    /// read→mutate→write, no concurrent writer can slip a stale whole
    /// value over this update (or be overwritten by it).
    pub fn update_raw<R, F>(&self, key: &str, update: F) -> Result<R>
    where
        F: FnOnce(Option<&str>) -> Result<(Option<String>, R)>,
    {
        let conn = self.lock();
        let old = Self::get_on(&conn, key)?;
        let (replacement, out) = update(old.as_deref())?;
        if let Some(value) = replacement {
            Self::set_on(&conn, key, &value)?;
        }
        Ok(out)
    }

    /// Atomic read-modify-write of one JSON value under a SINGLE lock
    /// acquisition: the JSON counterpart of [`KvStore::update_raw`].
    /// A corrupt stored value surfaces as an error, exactly like
    /// [`KvStore::get_json`].
    pub fn update_json<T, R, F>(&self, key: &str, update: F) -> Result<R>
    where
        T: DeserializeOwned + Serialize,
        F: FnOnce(Option<T>) -> Result<(Option<T>, R)>,
    {
        let conn = self.lock();
        let old: Option<T> = match Self::get_on(&conn, key)? {
            Some(raw) => Some(serde_json::from_str(&raw)?),
            None => None,
        };
        let (replacement, out) = update(old)?;
        if let Some(value) = replacement {
            let raw = serde_json::to_string(&value)?;
            Self::set_on(&conn, key, &raw)?;
        }
        Ok(out)
    }

    /// Reads a JSON-encoded value, or `None` when the key is absent.
    pub fn get_json<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>> {
        match self.get(key)? {
            Some(raw) => Ok(Some(serde_json::from_str(&raw)?)),
            None => Ok(None),
        }
    }

    /// Writes a value serialized as JSON.
    pub fn set_json<T: Serialize>(&self, key: &str, value: &T) -> Result<()> {
        let raw = serde_json::to_string(value)?;
        self.set(key, &raw)
    }

    /// Lists all `(key, value)` pairs whose key starts with `prefix`,
    /// ordered by key. `LIKE` metacharacters in the prefix are escaped.
    pub fn list_prefix(&self, prefix: &str) -> Result<Vec<(String, String)>> {
        let conn = self.lock();
        let pattern = format!("{}%", escape_like(prefix));
        let mut stmt =
            conn.prepare("SELECT key, value FROM kv WHERE key LIKE ?1 ESCAPE '\\' ORDER BY key ASC")?;
        let pairs = stmt
            .query_map(params![pattern], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<Vec<(String, String)>>>()?;
        Ok(pairs)
    }

    /// Deletes all keys starting with `prefix`. Returns the number removed.
    pub fn clear_prefix(&self, prefix: &str) -> Result<u64> {
        let conn = self.lock();
        let pattern = format!("{}%", escape_like(prefix));
        let changed = conn.execute(
            "DELETE FROM kv WHERE key LIKE ?1 ESCAPE '\\'",
            params![pattern],
        )?;
        Ok(changed as u64)
    }
}

/// Escapes `\`, `%` and `_` so a prefix is matched literally in a `LIKE`.
fn escape_like(prefix: &str) -> String {
    let mut out = String::with_capacity(prefix.len());
    for c in prefix.chars() {
        if c == '\\' || c == '%' || c == '_' {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::super::open_test_db;
    use serde::{Deserialize, Serialize};

    #[derive(Debug, Serialize, Deserialize, PartialEq)]
    struct Policy {
        allow: Vec<String>,
        max_messages: u32,
    }

    #[test]
    fn kv_crud_round_trip() {
        let db = open_test_db();
        let kv = db.kv();

        assert!(kv.get("settings.theme").expect("get").is_none());

        kv.set("settings.theme", "dark").expect("set");
        assert_eq!(kv.get("settings.theme").expect("get").as_deref(), Some("dark"));

        kv.set("settings.theme", "light").expect("overwrite");
        assert_eq!(kv.get("settings.theme").expect("get").as_deref(), Some("light"));

        assert!(kv.delete("settings.theme").expect("delete"));
        assert!(kv.get("settings.theme").expect("get").is_none());
        assert!(!kv.delete("settings.theme").expect("delete again"));
    }

    #[test]
    fn kv_json_round_trip() {
        let db = open_test_db();
        let kv = db.kv();

        let policy = Policy {
            allow: vec!["chat".to_string(), "voice".to_string()],
            max_messages: 100,
        };
        kv.set_json("groups.policy.123", &policy).expect("set_json");
        let back: Option<Policy> = kv.get_json("groups.policy.123").expect("get_json");
        assert_eq!(back, Some(policy));

        let missing: Option<Policy> = kv.get_json("groups.policy.999").expect("get_json");
        assert!(missing.is_none());
    }

    #[test]
    fn prefix_listing_and_clearing() {
        let db = open_test_db();
        let kv = db.kv();

        kv.set("marketplace.installed.a", "1").expect("set");
        kv.set("marketplace.installed.b", "1").expect("set");
        kv.set("groups.muted.1", "1").expect("set");
        kv.set("settings.x", "y").expect("set");

        let installed = kv.list_prefix("marketplace.installed.").expect("list");
        assert_eq!(
            installed,
            vec![
                ("marketplace.installed.a".to_string(), "1".to_string()),
                ("marketplace.installed.b".to_string(), "1".to_string()),
            ]
        );

        // LIKE metacharacters in a prefix are matched literally.
        kv.set("weird%key", "v").expect("set");
        assert_eq!(kv.list_prefix("weird%").expect("list").len(), 1);
        assert_eq!(kv.list_prefix("weird").expect("list").len(), 1);

        assert_eq!(kv.clear_prefix("marketplace.installed.").expect("clear"), 2);
        assert!(kv.list_prefix("marketplace.installed.").expect("list").is_empty());
        // Other namespaces are untouched.
        assert_eq!(kv.get("groups.muted.1").expect("get").as_deref(), Some("1"));
    }
}
