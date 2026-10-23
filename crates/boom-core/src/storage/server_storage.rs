//! SQLite-backed implementation of the server's [`Storage`](crate::server::state::Storage) trait.
//!
//! [`SqliteStorage`] wraps a [`super::Storage`] handle (one `Mutex<Connection>`,
//! already `Send + Sync`) and maps the trait's bots/groups/marketplace calls
//! onto the existing schema:
//!
//! - **bots**: the `bots` table keeps `id`/`name`/`system_prompt`/`active`
//!   (`active` = available/online; every bot is active, `set_active` only
//!   ever turns the flag on and never deactivates others); the richer API
//!   fields (`description`, `avatar_emoji`, `allowed_tools`, `denied_tools`,
//!   `channel_bindings`, `created_at`, `updated_at`) live as a JSON blob in
//!   `kv` under `bots.meta.<id>`.
//!   Additive, no schema migration needed — rows written before this existed
//!   simply get default meta values.
//! - **groups**: group rows live in `kv` as JSON blobs under
//!   `groups.registered.<channel>/<group_id>` (the message pipeline registers
//!   them via [`SqliteStorage::register_group`]; the API never invents groups).
//! - **marketplace**: installed plugins live in `kv` as JSON blobs under
//!   `marketplace.installed.<name>`; disabled builtin tools live as a JSON
//!   array under `marketplace.disabled_tools`.
//!
//! Patch/validation semantics mirror [`crate::server::defaults::MemoryStorage`]
//! exactly (same error strings, same field rules), so swapping the backend
//! does not change the JSON API contract.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::{Result as StoreResult, Storage as DbStorage, StorageError as DbError};
use crate::server::state::{
    epoch_to_iso, normalize_avatar_color, normalize_avatar_variant, normalize_str_list, now_epoch, now_iso,
    Bot as ApiBot,
    BotGroup as ApiBotGroup, BotGroupMessage as ApiBotGroupMessage, Group as ApiGroup,
    GroupMessageMeta as ApiGroupMessageMeta,
    MessageReaction as ApiMessageReaction, NewBot as ApiNewBot, PluginMeta as ApiPluginMeta,
    SessionMessage as ApiSessionMessage, SessionSummary as ApiSessionSummary, Storage as ApiStorage, StorageError as ApiError,
};

/// kv key prefix for per-bot metadata JSON.
const BOT_META_PREFIX: &str = "bots.meta.";
/// kv key prefix for registered group JSON blobs.
const GROUP_PREFIX: &str = "groups.registered.";
/// kv key prefix for installed plugin JSON blobs.
const PLUGIN_PREFIX: &str = "marketplace.installed.";
/// kv key holding the JSON array of disabled builtin tool names.
const DISABLED_TOOLS_KEY: &str = "marketplace.disabled_tools";

/// The API-facing bot fields that do not fit the `bots` table, kept as one
/// JSON blob in `kv`. Timestamps use the same `YYYY-MM-DDTHH:MM:SS` shape as
/// the rest of the API surface.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct BotMeta {
    #[serde(default)]
    description: String,
    #[serde(default = "default_avatar")]
    avatar_emoji: String,
    #[serde(default)]
    avatar_variant: Option<String>,
    #[serde(default)]
    avatar_color: Option<String>,
    #[serde(default)]
    allowed_tools: Vec<String>,
    #[serde(default)]
    denied_tools: Vec<String>,
    #[serde(default)]
    channel_bindings: Vec<String>,
    #[serde(default)]
    skill_names: Vec<String>,
    /// Provider this bot calls (None = use global active provider).
    #[serde(default)]
    provider_id: Option<String>,
    /// Model this bot uses with its provider (None = provider default).
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    updated_at: String,
}

fn default_avatar() -> String {
    "🤖".to_string()
}

fn api_error(e: DbError) -> ApiError {
    ApiError::Internal(e.to_string())
}

fn bot_meta_key(id: &str) -> String {
    format!("{BOT_META_PREFIX}{id}")
}

fn group_key(channel: &str, group_id: &str) -> String {
    format!("{GROUP_PREFIX}{channel}/{group_id}")
}

fn plugin_key(name: &str) -> String {
    format!("{PLUGIN_PREFIX}{name}")
}

/// SQLite-backed [`ApiStorage`].
///
/// `Send + Sync`: the inner [`DbStorage`] serializes its single connection
/// with a `Mutex`, and the id counter is an [`AtomicU64`].
pub struct SqliteStorage {
    db: DbStorage,
    next_bot: AtomicU64,
}

impl SqliteStorage {
    /// Wrap an already-open database handle.
    pub fn new(db: DbStorage) -> Self {
        Self {
            db,
            // Seed from the clock so ids stay unique across restarts even
            // when two processes create bots within the same second (the
            // process id is part of the id as well).
            next_bot: AtomicU64::new(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.subsec_nanos() as u64)
                    .unwrap_or(0),
            ),
        }
    }

    /// Open `~/.boom/boom.db` (creating it, mode 0600) and wrap it.
    pub fn open_default() -> StoreResult<Self> {
        Ok(Self::new(DbStorage::open_default()?))
    }

    /// Borrow the underlying database handle (e.g. for session/provider
    /// stores that share the same file).
    pub fn inner(&self) -> &DbStorage {
        &self.db
    }

    /// Register (or refresh) a group row. The message pipeline calls this;
    /// the HTTP API never invents groups, mirroring the Python behaviour.
    pub fn register_group(&self, group: &ApiGroup) -> StoreResult<()> {
        self.db
            .kv()
            .set_json(&group_key(&group.channel, &group.group_id), group)
    }

    fn bot_meta(&self, id: &str) -> StoreResult<BotMeta> {
        let meta: Option<BotMeta> = self.db.kv().get_json(&bot_meta_key(id))?;
        Ok(meta.unwrap_or_default())
    }

    fn save_bot_meta(&self, id: &str, meta: &BotMeta) -> StoreResult<()> {
        self.db.kv().set_json(&bot_meta_key(id), meta)
    }

    /// Combine one `bots` table row with its kv metadata blob into the
    /// API-facing [`ApiBot`].
    fn to_api_bot(&self, row: super::Bot) -> StoreResult<ApiBot> {
        let meta = self.bot_meta(&row.id)?;
        Ok(ApiBot {
            id: row.id,
            name: row.name,
            description: meta.description,
            system_prompt: row.system_prompt,
            avatar_emoji: meta.avatar_emoji,
            avatar_variant: meta.avatar_variant,
            avatar_color: meta.avatar_color,
            allowed_tools: meta.allowed_tools,
            denied_tools: meta.denied_tools,
            channel_bindings: meta.channel_bindings,
            skill_names: meta.skill_names,
            provider_id: meta.provider_id,
            model: meta.model,
            created_at: meta.created_at,
            updated_at: meta.updated_at,
            is_active: row.active,
        })
    }

    fn get_group_row(&self, channel: &str, group_id: &str) -> StoreResult<Option<ApiGroup>> {
        let group: Option<ApiGroup> = self.db.kv().get_json(&group_key(channel, group_id))?;
        Ok(group)
    }

    fn next_bot_id(&self) -> String {
        let n = self.next_bot.fetch_add(1, Ordering::Relaxed);
        format!("bot_{}_{}_{}", now_epoch(), std::process::id(), n)
    }
}

// ---------------------------------------------------------------------------
// Turn-trace mapping note (persist-design §2.3c, persist-memory slice)
//
// The server trait now carries `&GroupMessageMeta`
// (`crate::server::state::GroupMessageMeta`). The SQLite store's twin
// type — `crate::storage::GroupMessageMeta` with
// `BotGroupStore::add_message_with_meta(.., meta: &GroupMessageMeta)
//   -> Result<GroupMessageRecord>` and
// `BotGroupStore::list_messages_with_meta(..)
//   -> Result<Vec<GroupMessageRecord>>` — lands with the persist-sqlite
// slice (`worker/w2-persist-sqlite @fd7594d`) and does NOT exist on this
// branch's base (`main @190a48f`), whose store only has the legacy
// `add_message(..) -> Result<BotGroupMessage>` /
// `list_messages(..) -> Result<Vec<BotGroupMessage>>`.
//
// So on this branch `add_bot_group_message` / `list_bot_group_messages`
// below keep calling the legacy entry points and re-attach the meta to
// the returned message in memory via `BotGroupMessage::apply_meta`
// (write return value is contract-correct; DB persistence of the five
// columns is the sqlite slice's part). At integration, the two marked
// call sites swap to `add_message_with_meta` /
// `list_messages_with_meta` with a field-for-field conversion between
// the twin metas (they are identical in names/types/serde rules) —
// exact snippet in REPORT-persist-memory.md, "lệch cần integrator xử
// lý". Once the twins are unified into one type the conversion is a
// plain pass-through.
//
// INTEGRATION DONE (wave-2, main agent): the swaps below now call the
// with-meta store entry points via the two converters here.
// ---------------------------------------------------------------------------

/// Field-for-field conversion between the twin metas (server trait →
/// SQLite store). The types are identical in names/types/serde rules.
fn api_meta_to_store_meta(meta: &ApiGroupMessageMeta) -> crate::storage::GroupMessageMeta {
    crate::storage::GroupMessageMeta {
        plan: meta
            .plan
            .iter()
            .map(|s| crate::storage::GroupPlanStep {
                text: s.text.clone(),
                status: s.status.clone(),
            })
            .collect(),
        thought: meta.thought.clone(),
        narration: meta.narration.clone(),
        synthesis: meta.synthesis,
        dm_id: meta.dm_id.clone(),
        reply_to_id: meta.reply_to_id.clone(),
    }
}

/// Field-for-field conversion between the twin metas (SQLite store →
/// server trait).
fn store_meta_to_api(meta: &crate::storage::GroupMessageMeta) -> ApiGroupMessageMeta {
    ApiGroupMessageMeta {
        plan: meta
            .plan
            .iter()
            .map(|s| crate::server::state::GroupPlanStep {
                text: s.text.clone(),
                status: s.status.clone(),
            })
            .collect(),
        thought: meta.thought.clone(),
        narration: meta.narration.clone(),
        synthesis: meta.synthesis,
        dm_id: meta.dm_id.clone(),
        reply_to_id: meta.reply_to_id.clone(),
    }
}

impl ApiStorage for SqliteStorage {
    // -- bots --

    fn list_bots(&self) -> Vec<ApiBot> {
        let rows = match self.db.bots().list() {
            Ok(rows) => rows,
            Err(_) => return Vec::new(),
        };
        let mut bots: Vec<ApiBot> = rows
            .into_iter()
            .filter_map(|row| self.to_api_bot(row).ok())
            .collect();
        // Active bot first, then by name — mirrors MemoryStorage.
        bots.sort_by(|a, b| {
            b.is_active
                .cmp(&a.is_active)
                .then_with(|| a.name.cmp(&b.name))
                .then_with(|| a.id.cmp(&b.id))
        });
        bots
    }

    fn create_bot(&self, input: ApiNewBot) -> Result<ApiBot, ApiError> {
        if input.name.trim().is_empty() {
            return Err(ApiError::Invalid("name is required".to_string()));
        }
        let id = self.next_bot_id();
        let now = now_iso();
        let name = input.name.trim().to_string();
        let row = self
            .db
            .bots()
            .create(&super::NewBot {
                id: id.clone(),
                name: name.clone(),
                system_prompt: input.system_prompt.clone(),
                model: String::new(),
                provider: String::new(),
            })
            .map_err(api_error)?;
        let meta = BotMeta {
            description: input.description,
            avatar_emoji: if input.avatar_emoji.is_empty() {
                default_avatar()
            } else {
                input.avatar_emoji
            },
            avatar_variant: input.avatar_variant,
            avatar_color: input.avatar_color,
            allowed_tools: input.allowed_tools.unwrap_or_default(),
            denied_tools: input.denied_tools.unwrap_or_default(),
            channel_bindings: input.channel_bindings.unwrap_or_default(),
            skill_names: input.skill_names,
            provider_id: input.provider_id,
            model: input.model,
            created_at: now.clone(),
            updated_at: now,
        };
        self.save_bot_meta(&id, &meta).map_err(api_error)?;
        self.to_api_bot(row).map_err(api_error)
    }

    fn get_bot(&self, id: &str) -> Option<ApiBot> {
        let row = self.db.bots().get(id).ok()??;
        self.to_api_bot(row).ok()
    }

    fn update_bot(&self, id: &str, patch: &Map<String, Value>) -> Result<ApiBot, ApiError> {
        if id.trim().is_empty() {
            return Err(ApiError::Invalid(
                "bot_id must be a non-empty string".to_string(),
            ));
        }
        let row = self
            .db
            .bots()
            .get(id)
            .map_err(api_error)?
            .ok_or_else(|| ApiError::NotFound(format!("bot not found: '{id}'")))?;

        // Split the patch into table fields (name/system_prompt) and kv
        // meta fields, with the exact validation rules MemoryStorage uses.
        let mut table_patch = super::BotPatch::default();
        let mut meta = self.bot_meta(id).map_err(api_error)?;
        let mut touched = false;

        for (key, value) in patch {
            match key.as_str() {
                "name" => {
                    let name = value.as_str().ok_or_else(|| {
                        ApiError::Invalid("name must be a non-empty string".to_string())
                    })?;
                    if name.trim().is_empty() {
                        return Err(ApiError::Invalid(
                            "name must be a non-empty string".to_string(),
                        ));
                    }
                    table_patch.name = Some(name.trim().to_string());
                    touched = true;
                }
                "provider_id" | "model" => {
                    let s = value.as_str().ok_or_else(|| {
                        ApiError::Invalid(format!("{key} must be a string"))
                    })?;
                    // Empty string clears back to "use global default".
                    let v = if s.trim().is_empty() { None } else { Some(s.to_string()) };
                    if key == "provider_id" {
                        meta.provider_id = v;
                    } else {
                        meta.model = v;
                    }
                    touched = true;
                }
                "description" | "system_prompt" => {
                    let s = value.as_str().ok_or_else(|| {
                        ApiError::Invalid(format!("{key} must be a string"))
                    })?;
                    if key == "description" {
                        meta.description = s.to_string();
                    } else {
                        table_patch.system_prompt = Some(s.to_string());
                    }
                    touched = true;
                }
                "avatar_emoji" => {
                    let s = value.as_str().ok_or_else(|| {
                        ApiError::Invalid("avatar_emoji must be a string".to_string())
                    })?;
                    meta.avatar_emoji = if s.is_empty() {
                        default_avatar()
                    } else {
                        s.to_string()
                    };
                    touched = true;
                }
                "avatar_variant" => {
                    // JSON null clears the choice (back to hash-derived).
                    if value.is_null() {
                        meta.avatar_variant = None;
                    } else {
                        let s = value.as_str().ok_or_else(|| {
                            ApiError::Invalid("avatar_variant must be a string".to_string())
                        })?;
                        meta.avatar_variant =
                            normalize_avatar_variant(Some(s)).map_err(ApiError::Invalid)?;
                    }
                    touched = true;
                }
                "avatar_color" => {
                    if value.is_null() {
                        meta.avatar_color = None;
                    } else {
                        let s = value.as_str().ok_or_else(|| {
                            ApiError::Invalid("avatar_color must be a string".to_string())
                        })?;
                        meta.avatar_color =
                            normalize_avatar_color(Some(s)).map_err(ApiError::Invalid)?;
                    }
                    touched = true;
                }
                "allowed_tools" | "denied_tools" | "channel_bindings" | "skill_names" => {
                    let list = normalize_str_list(value, key).map_err(ApiError::Invalid)?;
                    match key.as_str() {
                        "allowed_tools" => meta.allowed_tools = list,
                        "denied_tools" => meta.denied_tools = list,
                        "skill_names" => meta.skill_names = list,
                        _ => meta.channel_bindings = list,
                    }
                    touched = true;
                }
                // Unknown fields are silently ignored, like Python/MemoryStorage.
                _ => {}
            }
        }
        if !touched {
            return Err(ApiError::Invalid("no updatable fields given".to_string()));
        }

        self.db.bots().update(id, &table_patch).map_err(api_error)?;
        meta.updated_at = now_iso();
        self.save_bot_meta(id, &meta).map_err(api_error)?;

        let row = self
            .db
            .bots()
            .get(id)
            .map_err(api_error)?
            .unwrap_or(row);
        self.to_api_bot(row).map_err(api_error)
    }

    fn delete_bot(&self, id: &str) -> bool {
        if id.trim().is_empty() {
            return false;
        }
        let deleted = self.db.bots().delete(id).unwrap_or(false);
        if deleted {
            // Best-effort cleanup of everything that references the bot,
            // otherwise groups keep ghost member IDs (later 404s) and
            // memories accumulate as dead rows.
            let _ = self.db.kv().delete(&bot_meta_key(id));
            let _ = self.db.bot_memories().clear(id);
            for group in self.db.bot_groups().list().unwrap_or_default() {
                if group.bot_ids.iter().any(|b| b == id) {
                    let _ = self.db.bot_groups().remove_bot(&group.id, id);
                }
            }
            // If the bot was a group's chief, clear the stale chief pointer
            // (effective_chief() would mask it, but don't leave dirty data).
            for group in self.db.bot_groups().list().unwrap_or_default() {
                if group.chief_bot_id.as_deref() == Some(id) {
                    let _ = self.db.bot_groups().clear_chief(&group.id);
                }
            }
        }
        deleted
    }

    fn set_active_bot(&self, id: &str) -> bool {
        let id = id.trim();
        if id.is_empty() {
            return false;
        }
        self.db.bots().set_active(id).unwrap_or(false)
    }

    fn active_bot(&self) -> Option<ApiBot> {
        let row = self.db.bots().active().ok()??;
        self.to_api_bot(row).ok()
    }

    // -- groups --

    fn list_groups(&self) -> Vec<ApiGroup> {
        let pairs = match self.db.kv().list_prefix(GROUP_PREFIX) {
            Ok(pairs) => pairs,
            Err(_) => return Vec::new(),
        };
        let mut groups: Vec<ApiGroup> = pairs
            .into_iter()
            .filter_map(|(_, raw)| serde_json::from_str(&raw).ok())
            .collect();
        groups.sort_by(|a, b| {
            a.channel
                .cmp(&b.channel)
                .then_with(|| a.group_id.cmp(&b.group_id))
        });
        groups
    }

    fn get_group(&self, channel: &str, group_id: &str) -> Option<ApiGroup> {
        self.get_group_row(channel, group_id).ok()?
    }

    fn set_group_muted(
        &self,
        channel: &str,
        group_id: &str,
        muted: bool,
    ) -> Result<(), ApiError> {
        let mut group = self
            .get_group_row(channel, group_id)
            .map_err(api_error)?
            .ok_or_else(|| {
                ApiError::NotFound(format!("group not registered: {channel}/{group_id}"))
            })?;
        let mut settings = group.settings.as_object().cloned().unwrap_or_default();
        settings.insert("muted".to_string(), Value::Bool(muted));
        group.settings = Value::Object(settings);
        self.db
            .kv()
            .set_json(&group_key(channel, group_id), &group)
            .map_err(api_error)?;
        Ok(())
    }

    fn set_group_policy(
        &self,
        channel: &str,
        group_id: &str,
        policy: &Value,
    ) -> Result<Value, ApiError> {
        // Must be JSON-serializable (it always is as serde_json::Value).
        serde_json::to_string(policy)
            .map_err(|e| ApiError::Invalid(format!("policy is not JSON-serializable: {e}")))?;
        let mut group = self
            .get_group_row(channel, group_id)
            .map_err(api_error)?
            .ok_or_else(|| {
                ApiError::NotFound(format!(
                    "group not registered: channel='{channel}' group_id='{group_id}'"
                ))
            })?;
        group.policy = policy.clone();
        self.db
            .kv()
            .set_json(&group_key(channel, group_id), &group)
            .map_err(api_error)?;
        Ok(policy.clone())
    }

    // -- bot groups --

    fn create_bot_group(&self, name: &str, bot_ids: Vec<String>) -> Result<ApiBotGroup, ApiError> {
        let name = name.trim();
        if name.is_empty() {
            return Err(ApiError::Invalid("name is required".to_string()));
        }
        for id in &bot_ids {
            let exists = self.db.bots().get(id).map_err(api_error)?.is_some();
            if !exists {
                return Err(ApiError::NotFound(format!("unknown bot_id: '{id}'")));
            }
        }
        self.db.bot_groups().create(name, &bot_ids).map_err(api_error)
    }

    fn list_bot_groups(&self) -> Vec<ApiBotGroup> {
        self.db.bot_groups().list().unwrap_or_default()
    }

    fn get_bot_group(&self, id: &str) -> Option<ApiBotGroup> {
        self.db.bot_groups().get(id).ok()?
    }

    fn delete_bot_group(&self, id: &str) -> bool {
        if id.trim().is_empty() {
            return false;
        }
        self.db.bot_groups().delete(id).unwrap_or(false)
    }

    fn clear_bot_group_messages(&self, id: &str) -> bool {
        if id.trim().is_empty() {
            return false;
        }
        self.db.bot_groups().clear_messages(id).unwrap_or(false)
    }

    fn add_bot_to_group(&self, group_id: &str, bot_id: &str) -> Result<ApiBotGroup, ApiError> {
        if self.db.bots().get(bot_id).map_err(api_error)?.is_none() {
            return Err(ApiError::NotFound(format!("unknown bot_id: '{bot_id}'")));
        }
        self.db
            .bot_groups()
            .add_bot(group_id, bot_id)
            .map_err(api_error)?
            .ok_or_else(|| ApiError::NotFound(format!("bot group not found: '{group_id}'")))
    }

    fn remove_bot_from_group(
        &self,
        group_id: &str,
        bot_id: &str,
    ) -> Result<ApiBotGroup, ApiError> {
        let group = self
            .db
            .bot_groups()
            .get(group_id)
            .map_err(api_error)?
            .ok_or_else(|| ApiError::NotFound(format!("bot group not found: '{group_id}'")))?;
        if !group.bot_ids.iter().any(|b| b == bot_id) {
            return Err(ApiError::NotFound(format!(
                "bot '{bot_id}' is not in group '{group_id}'"
            )));
        }
        self.db
            .bot_groups()
            .remove_bot(group_id, bot_id)
            .map_err(api_error)?
            .ok_or_else(|| ApiError::NotFound(format!("bot group not found: '{group_id}'")))
    }

    fn set_group_chief(
        &self,
        group_id: &str,
        bot_id: &str,
    ) -> Result<ApiBotGroup, ApiError> {
        // Validate the group exists and the bot is a member (mirrors
        // MemoryStorage; the route promises "unknown bot or non-member → 404").
        let group = self
            .db
            .bot_groups()
            .get(group_id)
            .map_err(api_error)?
            .ok_or_else(|| ApiError::NotFound(format!("bot group not found: '{group_id}'")))?;
        if !group.bot_ids.iter().any(|b| b == bot_id) {
            return Err(ApiError::NotFound(format!(
                "bot '{bot_id}' is not in group '{group_id}'"
            )));
        }
        self.db
            .bot_groups()
            .set_chief(group_id, bot_id)
            .map_err(api_error)?
            .ok_or_else(|| ApiError::NotFound(format!("bot group not found: '{group_id}'")))
    }

    fn add_bot_group_message(
        &self,
        group_id: &str,
        bot_id: &str,
        bot_name: &str,
        text: &str,
        meta: &ApiGroupMessageMeta,
    ) -> Result<ApiBotGroupMessage, ApiError> {
        if self
            .db
            .bot_groups()
            .get(group_id)
            .map_err(api_error)?
            .is_none()
        {
            return Err(ApiError::NotFound(format!(
                "bot group not found: '{group_id}'"
            )));
        }
        // Wired at wave-2 integration: persist through the with-meta
        // store entry point so the five trace columns land in SQLite;
        // apply_meta on the way out is a no-op safeguard (the store
        // already folded the same meta into the message's flat fields).
        let record = self
            .db
            .bot_groups()
            .add_message_with_meta(group_id, bot_id, bot_name, text, &api_meta_to_store_meta(meta))
            .map_err(api_error)?;
        let mut msg = record.message;
        msg.apply_meta(&store_meta_to_api(&record.meta));
        Ok(msg)
    }

    fn list_bot_group_messages(&self, group_id: &str) -> Vec<ApiBotGroupMessage> {
        // Wired at wave-2 integration: read records with their traces
        // and fold each record's meta into its message's flat fields.
        self.db
            .bot_groups()
            .list_messages_with_meta(group_id)
            .map(|records| {
                records
                    .into_iter()
                    .map(|record| {
                        let mut msg = record.message;
                        msg.apply_meta(&store_meta_to_api(&record.meta));
                        msg
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn toggle_group_message_reaction(
        &self,
        message_id: &str,
        emoji: &str,
    ) -> Result<Vec<ApiMessageReaction>, ApiError> {
        let store = self.db.bot_groups();
        // The message must exist; callers verify group membership.
        if store
            .message_group(message_id)
            .map_err(api_error)?
            .is_none()
        {
            return Err(ApiError::NotFound(format!(
                "group message not found: '{message_id}'"
            )));
        }
        store.toggle_reaction(message_id, emoji).map_err(api_error)?;
        store.reactions_for_message(message_id).map_err(api_error)
    }

    fn create_bot_dm(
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
    ) -> Result<crate::groups::dm::BotDM, ApiError> {
        if let Some(gid) = group_id {
            if self
                .db
                .bot_groups()
                .get(gid)
                .map_err(api_error)?
                .is_none()
            {
                return Err(ApiError::NotFound(format!(
                    "bot group not found: '{gid}'"
                )));
            }
        }
        self.db
            .bot_groups()
            .create_dm(
                group_id,
                from_bot_id,
                from_bot_name,
                to_bot_id,
                to_bot_name,
                task,
                context,
                depth,
                reply_to_msg_id,
            )
            .map_err(api_error)
    }

    fn resolve_bot_dm(
        &self,
        dm_id: &str,
        reply: Option<&str>,
        status: crate::groups::dm::DmStatus,
    ) -> Result<bool, ApiError> {
        self.db
            .bot_groups()
            .resolve_dm(dm_id, reply, status)
            .map_err(api_error)
    }

    fn list_bot_dms(&self, group_id: &str) -> Vec<crate::groups::dm::BotDM> {
        self.db.bot_groups().list_dms(group_id).unwrap_or_default()
    }

    fn list_global_dms(&self) -> Vec<crate::groups::dm::BotDM> {
        self.db.bot_groups().list_global_dms().unwrap_or_default()
    }

    fn messaging_between_bots(&self) -> bool {
        // kv key `settings.messaging_between_bots`: "0" = OFF, anything else (or missing) = ON.
        self.db
            .kv()
            .get("settings.messaging_between_bots")
            .ok()
            .flatten()
            .map(|v| v.trim() != "0")
            .unwrap_or(true)
    }

    fn set_messaging_between_bots(&self, enabled: bool) -> Result<(), ApiError> {
        self.db
            .kv()
            .set(
                "settings.messaging_between_bots",
                if enabled { "1" } else { "0" },
            )
            .map_err(api_error)
    }

    fn sidebar_order(&self) -> Vec<String> {
        // kv key `ui.sidebar_order`: JSON array of "bot:<id>" / "group:<id>".
        // Missing or corrupt = default order (empty vec).
        self.db
            .kv()
            .get("ui.sidebar_order")
            .ok()
            .flatten()
            .and_then(|raw| serde_json::from_str::<Vec<String>>(&raw).ok())
            .unwrap_or_default()
    }

    fn set_sidebar_order(&self, order: Vec<String>) -> Result<(), ApiError> {
        // ApiError IS StorageError here (aliased import); build it directly.
        let raw = serde_json::to_string(&order)
            .map_err(|e| ApiError::Internal(format!("failed to serialize sidebar order: {e}")))?;
        self.db.kv().set("ui.sidebar_order", &raw).map_err(api_error)
    }

    // -- sessions --

    fn list_sessions(&self) -> Vec<ApiSessionSummary> {
        let sessions = match self.db.sessions().list_sessions() {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };
        sessions
            .into_iter()
            .map(|s| {
                let message_count = self
                    .db
                    .sessions()
                    .message_count(&s.id)
                    .unwrap_or(0);
                ApiSessionSummary {
                    id: s.id,
                    title: s.title,
                    created_at: epoch_to_iso(s.created_at),
                    updated_at: epoch_to_iso(s.updated_at),
                    message_count,
                }
            })
            .collect()
    }

    fn touch_session(&self, session_id: &str) {
        // Best-effort: the chat request that triggered this must never fail
        // because a session row could not be written.
        let title: String = session_id.chars().take(100).collect();
        let _ = self.db.sessions().touch_session(session_id, &title);
    }

    fn append_session_message(&self, session_id: &str, role: &str, content: &str) {
        // Best-effort: history must never break the chat turn.
        // Ensure the session row exists first (messages has an FK to sessions).
        let title: String = session_id.chars().take(100).collect();
        let _ = self.db.sessions().touch_session(session_id, &title);
        let _ = self
            .db
            .sessions()
            .append_message(session_id, role, content);
    }

    fn list_session_messages(&self, session_id: &str) -> Vec<ApiSessionMessage> {
        self.db
            .sessions()
            .list_messages(session_id)
            .unwrap_or_default()
            .into_iter()
            .map(|m| ApiSessionMessage {
                id: m.id,
                role: m.role,
                content: m.content,
                created_at: m.created_at,
            })
            .collect()
    }

    fn clear_session_messages(&self, session_id: &str) {
        let _ = self.db.sessions().clear_messages(session_id);
    }

    fn compact_watermark(&self, session_id: &str) -> Option<i64> {
        // kv key `sessions.autocompact_watermark.<session_id>`: decimal
        // message id. Missing or corrupt = never compacted.
        self.db
            .kv()
            .get(&format!("sessions.autocompact_watermark.{session_id}"))
            .ok()
            .flatten()
            .and_then(|raw| raw.trim().parse::<i64>().ok())
    }

    fn set_compact_watermark(&self, session_id: &str, message_id: i64) -> Result<(), ApiError> {
        self.db
            .kv()
            .set(
                &format!("sessions.autocompact_watermark.{session_id}"),
                &message_id.to_string(),
            )
            .map_err(api_error)
    }

    fn channel_seen_ids(&self, channel: &str) -> Vec<String> {
        // kv key `channels.runner_seen.<channel>`: JSON array of
        // claimed inbound message ids, oldest first. Missing or
        // corrupt = nothing claimed yet.
        self.db
            .kv()
            .get(&format!("channels.runner_seen.{channel}"))
            .ok()
            .flatten()
            .and_then(|raw| serde_json::from_str::<Vec<String>>(&raw).ok())
            .unwrap_or_default()
    }

    fn set_channel_seen_ids(&self, channel: &str, ids: Vec<String>) -> Result<(), ApiError> {
        let raw = serde_json::to_string(&ids).map_err(|e| {
            ApiError::Internal(format!("failed to serialize channel seen ids: {e}"))
        })?;
        self.db
            .kv()
            .set(&format!("channels.runner_seen.{channel}"), &raw)
            .map_err(api_error)
    }

    fn channel_pause_until(&self, channel: &str, chat_id: &str) -> Option<i64> {
        // kv key `channels.runner_pause.<channel>.<chat_id>`: decimal
        // epoch seconds. Missing or corrupt = not paused.
        self.db
            .kv()
            .get(&format!("channels.runner_pause.{channel}.{chat_id}"))
            .ok()
            .flatten()
            .and_then(|raw| raw.trim().parse::<i64>().ok())
    }

    fn set_channel_pause_until(
        &self,
        channel: &str,
        chat_id: &str,
        until: i64,
    ) -> Result<(), ApiError> {
        self.db
            .kv()
            .set(
                &format!("channels.runner_pause.{channel}.{chat_id}"),
                &until.to_string(),
            )
            .map_err(api_error)
    }

    fn channel_poll_cursor(&self, channel: &str, chat_id: &str) -> Option<String> {
        // kv key `channels.runner_cursor.<channel>.<chat_id>`: the
        // newest platform message id the runner has fully processed
        // in that chat. Missing or blank = never polled.
        self.db
            .kv()
            .get(&format!("channels.runner_cursor.{channel}.{chat_id}"))
            .ok()
            .flatten()
            .map(|raw| raw.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    fn set_channel_poll_cursor(
        &self,
        channel: &str,
        chat_id: &str,
        cursor: &str,
    ) -> Result<(), ApiError> {
        self.db
            .kv()
            .set(
                &format!("channels.runner_cursor.{channel}.{chat_id}"),
                cursor,
            )
            .map_err(api_error)
    }

    // -- marketplace --

    fn plugins(&self) -> Vec<ApiPluginMeta> {
        let pairs = match self.db.kv().list_prefix(PLUGIN_PREFIX) {
            Ok(pairs) => pairs,
            Err(_) => return Vec::new(),
        };
        let mut plugins: Vec<ApiPluginMeta> = pairs
            .into_iter()
            .filter_map(|(_, raw)| serde_json::from_str(&raw).ok())
            .collect();
        plugins.sort_by(|a, b| a.name.cmp(&b.name));
        plugins
    }

    fn enable_plugin(&self, name: &str) -> Result<(), ApiError> {
        let key = plugin_key(name);
        let mut plugin: ApiPluginMeta = self
            .db
            .kv()
            .get_json(&key)
            .map_err(api_error)?
            .ok_or_else(|| ApiError::NotFound(format!("plugin '{name}' not found")))?;
        plugin.enabled = true;
        self.db.kv().set_json(&key, &plugin).map_err(api_error)?;
        Ok(())
    }

    fn install_plugin(&self, meta: &ApiPluginMeta) -> Result<(), ApiError> {
        self.db
            .kv()
            .set_json(&plugin_key(&meta.name), meta)
            .map_err(api_error)
    }

    fn uninstall_plugin(&self, name: &str) -> bool {
        self.db.kv().delete(&plugin_key(name)).unwrap_or(false)
    }

    fn disabled_tools(&self) -> BTreeSet<String> {
        let names: Option<Vec<String>> = self.db.kv().get_json(DISABLED_TOOLS_KEY).unwrap_or(None);
        names.unwrap_or_default().into_iter().collect()
    }

    fn set_tool_disabled(&self, name: &str, disabled: bool) {
        let mut set = self.disabled_tools();
        if disabled {
            set.insert(name.to_string());
        } else {
            set.remove(name);
        }
        let names: Vec<String> = set.into_iter().collect();
        let _ = self.db.kv().set_json(DISABLED_TOOLS_KEY, &names);
    }
}


#[cfg(test)]
#[path = "server_storage_tests.rs"]
mod tests;
