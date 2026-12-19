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
    ssh_host_ids: Vec<String>,
    #[serde(default)]
    external_agent_ids: Vec<String>,
    #[serde(default)]
    skill_names: Vec<String>,
    /// Provider this bot calls (None = use global active provider).
    #[serde(default)]
    provider_id: Option<String>,
    /// Model this bot uses with its provider (None = provider default).
    #[serde(default)]
    model: Option<String>,
    /// Template key this bot was minted from, when created via the
    /// template "use" flow. `#[serde(default)]`: meta blobs written
    /// before this field existed load as `None`.
    #[serde(default)]
    template_key: Option<String>,
    /// IDEA 2 sender allowlist (admission at intake). Additive
    /// exactly like `template_key`: old blobs load as empty =
    /// not enforced.
    #[serde(default)]
    sender_allowlist: Vec<crate::server::admission::AllowedSender>,
    /// Initiative-lite per-bot override (see `server::initiative`).
    /// Additive exactly like `template_key`: old blobs load as
    /// `None` = follow the global default.
    #[serde(default)]
    initiative_enabled: Option<bool>,
    /// Super Agent profile flag (see `server::super_agent`).
    /// Additive exactly like `initiative_enabled`: old blobs load
    /// as `None` = legacy bot, upgraded by the boot migration.
    #[serde(default)]
    super_agent: Option<bool>,
    /// Proactive Messages per-bot override (see
    /// `server::proactive`). Additive exactly like
    /// `initiative_enabled`: old blobs load as `None`.
    #[serde(default)]
    proactive_enabled: Option<bool>,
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

    /// Open `~/.dias/dias.db` (creating it, mode 0600) and wrap it.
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

    /// Combine one `bots` table row with its kv metadata blob into the
    /// API-facing [`ApiBot`].
    fn to_api_bot(&self, row: super::Bot) -> StoreResult<ApiBot> {
        let meta = self.bot_meta(&row.id)?;
        Ok(Self::api_bot_from(row, meta))
    }

    /// [`SqliteStorage::to_api_bot`] for a caller that already holds
    /// the meta (e.g. inside the create/update transaction, where
    /// re-reading it through the kv wrapper would deadlock on the
    /// connection mutex the caller already holds).
    fn api_bot_from(row: super::Bot, meta: BotMeta) -> ApiBot {
        ApiBot {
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
            ssh_host_ids: meta.ssh_host_ids,
            external_agent_ids: meta.external_agent_ids,
            skill_names: meta.skill_names,
            provider_id: meta.provider_id,
            model: meta.model,
            sender_allowlist: meta.sender_allowlist,
            template_key: meta.template_key,
            initiative_enabled: meta.initiative_enabled,
            super_agent: meta.super_agent,
            proactive_enabled: meta.proactive_enabled,
            created_at: meta.created_at,
            updated_at: meta.updated_at,
            is_active: row.active,
        }
    }

    /// Reads the meta blob for `id` from an already-locked (transacting)
    /// connection, with the same default-on-missing semantics as
    /// [`SqliteStorage::bot_meta`].
    fn bot_meta_on(conn: &rusqlite::Connection, id: &str) -> StoreResult<BotMeta> {
        let raw = super::KvStore::get_on(conn, &bot_meta_key(id))?;
        match raw {
            Some(raw) => Ok(serde_json::from_str(&raw)?),
            None => Ok(BotMeta::default()),
        }
    }

    fn get_group_row(&self, channel: &str, group_id: &str) -> StoreResult<Option<ApiGroup>> {
        let group: Option<ApiGroup> = self.db.kv().get_json(&group_key(channel, group_id))?;
        Ok(group)
    }

    fn next_bot_id(&self) -> String {
        let n = self.next_bot.fetch_add(1, Ordering::Relaxed);
        format!("bot_{}_{}_{}", now_epoch(), std::process::id(), n)
    }

    /// Session ids derived from one bot (A2-W2-06): exactly
    /// `botmsg_<bot>`, `botmsg_dm_<bot>`, and the group-context
    /// sessions `botmsg_<group>_<bot>`.
    ///
    /// Scoping is provable, not prefix-guessed:
    /// - the two private/DM ids are constructed exactly;
    /// - group sessions are constructed exactly for every KNOWN
    ///   group, and a structural scan additionally accepts a stored
    ///   session only when stripping the `botmsg_` prefix and the
    ///   `_<bot>` suffix leaves a known group id or a generated-format
    ///   group id (`bgroup_<digits>_<digits>_<digits>`). A bot id can
    ///   never appear as a `_<bot>` tail of another bot's session:
    ///   generated bot ids contain `bot_` only at position 0 (the rest
    ///   is digits/underscores), so `_<bot_id>` can only match where
    ///   this bot's id was written as the final component.
    fn derived_bot_session_ids(&self, bot_id: &str) -> Vec<String> {
        let mut out: BTreeSet<String> = BTreeSet::new();
        out.insert(format!("botmsg_{bot_id}"));
        out.insert(format!("botmsg_dm_{bot_id}"));
        let groups = self.db.bot_groups().list().unwrap_or_default();
        for group in &groups {
            out.insert(format!("botmsg_{}_{bot_id}", group.id));
        }
        let known: std::collections::HashSet<&str> =
            groups.iter().map(|g| g.id.as_str()).collect();
        if let Ok(sessions) = self.db.sessions().list_sessions() {
            for session in sessions {
                let Some(rest) = session.id.strip_prefix("botmsg_") else {
                    continue;
                };
                let Some(group_id) = rest.strip_suffix(&format!("_{bot_id}")) else {
                    continue;
                };
                if known.contains(group_id) || is_generated_group_id(group_id) {
                    out.insert(session.id);
                }
            }
        }
        out.into_iter().collect()
    }

    /// Session ids derived from one bot GROUP (A2-W2-06): exactly its
    /// `botmsg_<group>_<bot>` member sessions, constructed for the
    /// group's known members plus a structural scan.
    ///
    /// The scan's prefix carries the trailing `_` separator
    /// (`botmsg_<group>_`), so a DIFFERENT group whose id merely
    /// shares a character prefix (e.g. `…_3` vs `…_39`) cannot match —
    /// its next character after the shared part is a digit, not `_`.
    /// The remaining suffix is accepted only when it is a known
    /// member, a known bot id, or a generated-format bot id
    /// (`bot_<digits>_<digits>_<digits>` — `bot_` occurs only at its
    /// position 0), i.e. only when the session really is a
    /// group-member session of this group.
    fn derived_group_session_ids(&self, group_id: &str, members: &[String]) -> Vec<String> {
        let mut out: BTreeSet<String> = BTreeSet::new();
        for member in members {
            out.insert(format!("botmsg_{group_id}_{member}"));
        }
        let known_bots: BTreeSet<String> = self
            .db
            .bots()
            .list()
            .unwrap_or_default()
            .into_iter()
            .map(|b| b.id)
            .collect();
        let prefix = format!("botmsg_{group_id}_");
        if let Ok(sessions) = self.db.sessions().list_sessions() {
            for session in sessions {
                let Some(bot_id) = session.id.strip_prefix(&prefix) else {
                    continue;
                };
                if members.iter().any(|m| m == bot_id)
                    || known_bots.contains(bot_id)
                    || is_generated_bot_id(bot_id)
                {
                    out.insert(session.id);
                }
            }
        }
        out.into_iter().collect()
    }
}

/// True for a generated bot id: `bot_<digits>_<digits>_<digits>`
/// (epoch, pid, counter — see [`SqliteStorage::next_bot_id`]).
fn is_generated_bot_id(id: &str) -> bool {
    is_generated_id(id, "bot_")
}

/// True for a generated bot-group id:
/// `bgroup_<digits>_<digits>_<digits>` (epoch, pid, counter — see
/// `BotGroupStore::create`'s `group_id()`).
fn is_generated_group_id(id: &str) -> bool {
    is_generated_id(id, "bgroup_")
}

fn is_generated_id(id: &str, prefix: &str) -> bool {
    let Some(rest) = id.strip_prefix(prefix) else {
        return false;
    };
    let parts: Vec<&str> = rest.split('_').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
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
// (an integrator note in Vietnamese: "the drift is the integrator's
// to resolve"). Once the twins are unified into one type the conversion is a
// plain pass-through.
//
// INTEGRATION DONE: the swaps below now call the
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
                error: s.error.clone(),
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
                error: s.error.clone(),
            })
            .collect(),
        thought: meta.thought.clone(),
        narration: meta.narration.clone(),
        synthesis: meta.synthesis,
        dm_id: meta.dm_id.clone(),
        reply_to_id: meta.reply_to_id.clone(),
    }
}

impl From<super::Message> for ApiSessionMessage {
    fn from(m: super::Message) -> Self {
        Self { id: m.id, role: m.role, content: m.content, created_at: m.created_at }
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
        let new_row = super::NewBot {
            id: id.clone(),
            name: name.clone(),
            system_prompt: input.system_prompt.clone(),
            model: String::new(),
            provider: String::new(),
        };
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
            ssh_host_ids: Vec::new(),
            external_agent_ids: Vec::new(),
            skill_names: input.skill_names,
            provider_id: input.provider_id,
            model: input.model,
            sender_allowlist: Vec::new(),
            template_key: input.template_key,
            // A new bot is born Super (see `server::super_agent`):
            // the flag and the Initiative override land with the
            // record; the creation paths then apply the rest of
            // the package (Goal Runner + agent dispatch grants).
            initiative_enabled: Some(true),
            super_agent: Some(true),
            proactive_enabled: Some(true),
            created_at: now.clone(),
            updated_at: now,
        };
        // A2-W2-04: the bots row and the kv meta blob are written in
        // ONE transaction over the shared connection — if the meta
        // write fails, the row rolls back with it, so a failed create
        // can never leave a listed bot with silently-defaulted meta
        // (and a user retry can never duplicate it).
        self.db.with_locked_connection(|conn| {
            let tx = conn.transaction().map_err(|e| api_error(e.into()))?;
            let row = super::BotStore::create_on(&tx, &new_row).map_err(api_error)?;
            let raw = serde_json::to_string(&meta).map_err(|e| api_error(e.into()))?;
            super::KvStore::set_on(&tx, &bot_meta_key(&id), &raw).map_err(api_error)?;
            let bot = Self::api_bot_from(row, meta);
            tx.commit().map_err(|e| api_error(e.into()))?;
            Ok(bot)
        })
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
        // A2-W2-03 + W2-04: the whole read→validate→mutate→write runs
        // inside ONE transaction on the shared connection. The meta
        // blob can therefore never be overwritten from a stale read
        // (concurrent disjoint patches both survive), and the bots-row
        // write and the meta write commit — or roll back — together,
        // so a patch is never half-applied yet reported as failed.
        // Validation rules and error strings are unchanged; a
        // validation error aborts before any write, as before.
        self.db.with_locked_connection(|conn| {
            let tx = conn.transaction().map_err(|e| api_error(e.into()))?;
            let row = super::BotStore::get_on(&tx, id)
                .map_err(api_error)?
                .ok_or_else(|| ApiError::NotFound(format!("bot not found: '{id}'")))?;

            // Split the patch into table fields (name/system_prompt) and kv
            // meta fields, with the exact validation rules MemoryStorage uses.
            let mut table_patch = super::BotPatch::default();
            let mut meta = Self::bot_meta_on(&tx, id).map_err(api_error)?;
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
                    "allowed_tools" | "denied_tools" | "channel_bindings" | "skill_names"
                    | "ssh_host_ids" | "external_agent_ids" => {
                        let list = normalize_str_list(value, key).map_err(ApiError::Invalid)?;
                        match key.as_str() {
                            "allowed_tools" => meta.allowed_tools = list,
                            "denied_tools" => meta.denied_tools = list,
                            "skill_names" => meta.skill_names = list,
                            "ssh_host_ids" => meta.ssh_host_ids = list,
                            "external_agent_ids" => meta.external_agent_ids = list,
                            _ => meta.channel_bindings = list,
                        }
                        touched = true;
                    }
                    "sender_allowlist" => {
                        // IDEA 2: owner-only admission config.
                        meta.sender_allowlist =
                            crate::server::admission::parse_allowed_senders(value)
                                .map_err(ApiError::Invalid)?;
                        touched = true;
                    }
                    "initiative_enabled" => {
                        // Initiative-lite per-bot override: JSON
                        // null clears back to "follow the global
                        // default"; same rule as MemoryStorage.
                        if value.is_null() {
                            meta.initiative_enabled = None;
                        } else {
                            meta.initiative_enabled =
                                Some(value.as_bool().ok_or_else(|| {
                                    ApiError::Invalid(
                                        "initiative_enabled must be a boolean".to_string(),
                                    )
                                })?);
                        }
                        touched = true;
                    }
                    "super_agent" => {
                        // Super Agent profile flag: JSON null clears
                        // back to "legacy / undecided" (the boot
                        // migration will upgrade it); same rule as
                        // `initiative_enabled` / MemoryStorage.
                        if value.is_null() {
                            meta.super_agent = None;
                        } else {
                            meta.super_agent =
                                Some(value.as_bool().ok_or_else(|| {
                                    ApiError::Invalid(
                                        "super_agent must be a boolean".to_string(),
                                    )
                                })?);
                        }
                        touched = true;
                    }
                    "proactive_enabled" => {
                        // Proactive Messages per-bot override: JSON
                        // null clears back to "follow the Super
                        // fallback / global default"; same rule as
                        // MemoryStorage.
                        if value.is_null() {
                            meta.proactive_enabled = None;
                        } else {
                            meta.proactive_enabled =
                                Some(value.as_bool().ok_or_else(|| {
                                    ApiError::Invalid(
                                        "proactive_enabled must be a boolean".to_string(),
                                    )
                                })?);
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

            super::BotStore::update_on(&tx, id, &table_patch).map_err(api_error)?;
            meta.updated_at = now_iso();
            let raw = serde_json::to_string(&meta).map_err(|e| api_error(e.into()))?;
            super::KvStore::set_on(&tx, &bot_meta_key(id), &raw).map_err(api_error)?;

            let row = super::BotStore::get_on(&tx, id)
                .map_err(api_error)?
                .unwrap_or(row);
            let bot = Self::api_bot_from(row, meta);
            tx.commit().map_err(|e| api_error(e.into()))?;
            Ok(bot)
        })
    }

    fn delete_bot(&self, id: &str) -> bool {
        if id.trim().is_empty() {
            return false;
        }
        // A2-W2-04: the bots-row delete and the kv meta delete commit
        // in ONE transaction — a failure can no longer strand one
        // half of the bot. The referencing-data cleanup below stays
        // best-effort outside the transaction: it spans other stores
        // (bot groups, memories, sessions) whose own multi-statement
        // operations would each need the same lock, and today any of
        // them failing must not resurrect the bot or fail the delete.
        let deleted = self.db.with_locked_connection(|conn| {
            let tx = match conn.transaction() {
                Ok(tx) => tx,
                Err(_) => return false,
            };
            let deleted = match super::BotStore::delete_on(&tx, id) {
                Ok(d) => d,
                Err(_) => return false,
            };
            if deleted && super::KvStore::delete_on(&tx, &bot_meta_key(id)).is_err() {
                // Roll back by dropping the transaction: row and meta
                // must go together or not at all.
                return false;
            }
            match tx.commit() {
                Ok(()) => deleted,
                Err(_) => false,
            }
        });
        if deleted {
            // Best-effort cleanup of everything that references the bot,
            // otherwise groups keep ghost member IDs (later 404s) and
            // memories accumulate as dead rows.
            let _ = self.db.bot_memories().clear(id);
            // A2-W2-06: delete the bot's derived sessions (private,
            // DM and group-context) with their messages — without
            // this they stayed listed, readable and FTS-searchable
            // forever. Scoped strictly to this bot's own derived ids
            // (see `derived_bot_session_ids`); `delete_session` is
            // transactional and drops the messages (+FTS via triggers).
            for session_id in self.derived_bot_session_ids(id) {
                let _ = self.db.sessions().delete_session(&session_id);
            }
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
            // If the bot was the roster's Primary Bot, clear the
            // designation (Primary Bot design §3.1/Q28 — same
            // don't-leave-dirty-data rule as the chief pointer;
            // readers also resolve defensively, but the key must not
            // outlive the bot).
            if self.primary_bot_id().as_deref() == Some(id) {
                let _ = self.set_primary_bot_id(None);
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
        // A2-W2-03: mutate the registered-group blob under ONE kv
        // lock, so a concurrent policy write (a disjoint field of the
        // same blob) can no longer be erased by a stale whole-blob
        // rewrite — and vice versa.
        let found = self
            .db
            .kv()
            .update_json::<ApiGroup, bool, _>(
                &group_key(channel, group_id),
                |group| match group {
                    None => Ok((None, false)),
                    Some(mut group) => {
                        let mut settings =
                            group.settings.as_object().cloned().unwrap_or_default();
                        settings.insert("muted".to_string(), Value::Bool(muted));
                        group.settings = Value::Object(settings);
                        Ok((Some(group), true))
                    }
                },
            )
            .map_err(api_error)?;
        if !found {
            return Err(ApiError::NotFound(format!(
                "group not registered: {channel}/{group_id}"
            )));
        }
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
        // A2-W2-03: one-lock RMW of the group blob, as in
        // `set_group_muted` — a racing mute must survive this write.
        let found = self
            .db
            .kv()
            .update_json::<ApiGroup, bool, _>(
                &group_key(channel, group_id),
                |group| match group {
                    None => Ok((None, false)),
                    Some(mut group) => {
                        group.policy = policy.clone();
                        Ok((Some(group), true))
                    }
                },
            )
            .map_err(api_error)?;
        if !found {
            return Err(ApiError::NotFound(format!(
                "group not registered: channel='{channel}' group_id='{group_id}'"
            )));
        }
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
        // A2-W2-06: capture the members and the group's derived
        // session ids BEFORE the group row goes; after a successful
        // delete, remove exactly those `botmsg_<group>_<bot>` sessions
        // (with messages) — other groups' sessions, the bots' private
        // and DM sessions, and every non-`botmsg_` session survive.
        let members = self
            .get_bot_group(id)
            .map(|g| g.bot_ids)
            .unwrap_or_default();
        let session_ids = self.derived_group_session_ids(id, &members);
        let deleted = self.db.bot_groups().delete(id).unwrap_or(false);
        if deleted {
            for session_id in &session_ids {
                let _ = self.db.sessions().delete_session(session_id);
            }
        }
        deleted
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

    fn set_bot_group_hidden(
        &self,
        group_id: &str,
        hidden: bool,
    ) -> Result<ApiBotGroup, ApiError> {
        self.db
            .bot_groups()
            .set_hidden(group_id, hidden)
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

    fn create_blocked_bot_dm(
        &self,
        from_bot_id: &str,
        from_bot_name: &str,
        to_bot_id: &str,
        to_bot_name: &str,
        depth: u8,
        block_class: &str,
        block_origin: &str,
    ) -> Result<crate::groups::dm::BotDM, ApiError> {
        self.db
            .bot_groups()
            .create_blocked_dm(
                from_bot_id,
                from_bot_name,
                to_bot_id,
                to_bot_name,
                depth,
                block_class,
                block_origin,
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

    fn record_bot_dm_ack(
        &self,
        dm_id: &str,
        ack_text: &str,
        ack_at: i64,
    ) -> Result<bool, ApiError> {
        self.db
            .bot_groups()
            .try_record_dm_ack(dm_id, ack_text, ack_at)
            .map_err(api_error)
    }

    fn update_dm_marker_text(
        &self,
        group_id: &str,
        dm_id: &str,
        text: &str,
    ) -> Result<bool, ApiError> {
        self.db
            .bot_groups()
            .update_dm_marker_text(group_id, dm_id, text)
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

    fn sidebar_pins(&self) -> Vec<String> {
        // kv key `ui.sidebar_pins`: JSON array of "bot:<id>".
        // Missing or corrupt = nothing pinned (empty vec).
        self.db
            .kv()
            .get("ui.sidebar_pins")
            .ok()
            .flatten()
            .and_then(|raw| serde_json::from_str::<Vec<String>>(&raw).ok())
            .unwrap_or_default()
    }

    fn set_sidebar_pins(&self, pins: Vec<String>) -> Result<(), ApiError> {
        let raw = serde_json::to_string(&pins)
            .map_err(|e| ApiError::Internal(format!("failed to serialize sidebar pins: {e}")))?;
        self.db.kv().set("ui.sidebar_pins", &raw).map_err(api_error)
    }

    fn user_location(&self) -> Option<String> {
        // kv key `settings.user_location`: the address text the user
        // stated as their own. Blank/missing = never stated.
        self.db
            .kv()
            .get(crate::storage::USER_LOCATION_KEY)
            .ok()
            .flatten()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    }

    fn set_user_location(&self, location: Option<&str>) -> Result<(), ApiError> {
        match location.map(str::trim).filter(|v| !v.is_empty()) {
            Some(value) => self
                .db
                .kv()
                .set(crate::storage::USER_LOCATION_KEY, value)
                .map_err(api_error),
            // Clearing removes the key entirely (absent = unset).
            None => self
                .db
                .kv()
                .delete(crate::storage::USER_LOCATION_KEY)
                .map(|_| ())
                .map_err(api_error),
        }
    }

    fn user_location_auto(&self) -> Option<crate::storage::UserLocationAuto> {
        // kv key `settings.user_location_auto`: JSON UserLocationAuto.
        // Missing or corrupt = never detected.
        self.db
            .kv()
            .get_json(crate::storage::USER_LOCATION_AUTO_KEY)
            .ok()
            .flatten()
    }

    fn set_user_location_auto(
        &self,
        record: Option<&crate::storage::UserLocationAuto>,
    ) -> Result<(), ApiError> {
        match record {
            Some(record) => self
                .db
                .kv()
                .set_json(crate::storage::USER_LOCATION_AUTO_KEY, record)
                .map(|_| ())
                .map_err(api_error),
            // Clearing removes the key entirely (absent = never detected).
            None => self
                .db
                .kv()
                .delete(crate::storage::USER_LOCATION_AUTO_KEY)
                .map(|_| ())
                .map_err(api_error),
        }
    }

    fn user_location_auto_enabled(&self) -> bool {
        // kv key `settings.user_location_auto_enabled`: "0" = OFF,
        // anything else (or missing) = ON.
        self.db
            .kv()
            .get(crate::storage::USER_LOCATION_AUTO_ENABLED_KEY)
            .ok()
            .flatten()
            .map(|v| v.trim() != "0")
            .unwrap_or(true)
    }

    fn set_user_location_auto_enabled(&self, enabled: bool) -> Result<(), ApiError> {
        self.db
            .kv()
            .set(
                crate::storage::USER_LOCATION_AUTO_ENABLED_KEY,
                if enabled { "1" } else { "0" },
            )
            .map(|_| ())
            .map_err(api_error)
    }

    fn attention_config_raw(&self) -> Option<String> {
        // kv key `settings.attention_economy`: JSON AttentionConfig,
        // kept raw here — `server::attention` owns parsing.
        self.db
            .kv()
            .get(crate::storage::ATTENTION_ECONOMY_KEY)
            .ok()
            .flatten()
            .filter(|v| !v.trim().is_empty())
    }

    fn set_attention_config_raw(&self, raw: Option<&str>) -> Result<(), ApiError> {
        match raw.map(str::trim).filter(|v| !v.is_empty()) {
            Some(value) => self
                .db
                .kv()
                .set(crate::storage::ATTENTION_ECONOMY_KEY, value)
                .map_err(api_error),
            // Clearing removes the key entirely (absent = defaults).
            None => self
                .db
                .kv()
                .delete(crate::storage::ATTENTION_ECONOMY_KEY)
                .map(|_| ())
                .map_err(api_error),
        }
    }

    fn initiative_config_raw(&self) -> Option<String> {
        // kv key `settings.initiative`: JSON InitiativeConfig, kept
        // raw here — `server::initiative` owns parsing.
        self.db
            .kv()
            .get(crate::storage::INITIATIVE_KEY)
            .ok()
            .flatten()
            .filter(|v| !v.trim().is_empty())
    }

    fn set_initiative_config_raw(&self, raw: Option<&str>) -> Result<(), ApiError> {
        match raw.map(str::trim).filter(|v| !v.is_empty()) {
            Some(value) => self
                .db
                .kv()
                .set(crate::storage::INITIATIVE_KEY, value)
                .map_err(api_error),
            None => self
                .db
                .kv()
                .delete(crate::storage::INITIATIVE_KEY)
                .map(|_| ())
                .map_err(api_error),
        }
    }

    fn proactive_config_raw(&self) -> Option<String> {
        // kv key `settings.proactive`: JSON ProactiveConfig, kept
        // raw here — `server::proactive` owns parsing.
        self.db
            .kv()
            .get(crate::storage::PROACTIVE_KEY)
            .ok()
            .flatten()
            .filter(|v| !v.trim().is_empty())
    }

    fn set_proactive_config_raw(&self, raw: Option<&str>) -> Result<(), ApiError> {
        match raw.map(str::trim).filter(|v| !v.is_empty()) {
            Some(value) => self
                .db
                .kv()
                .set(crate::storage::PROACTIVE_KEY, value)
                .map_err(api_error),
            None => self
                .db
                .kv()
                .delete(crate::storage::PROACTIVE_KEY)
                .map(|_| ())
                .map_err(api_error),
        }
    }

    fn primary_bot_id(&self) -> Option<String> {
        // kv key `roster.primary_bot_id`: the designated bot's id,
        // absent = no primary.
        self.db
            .kv()
            .get(crate::storage::PRIMARY_BOT_ID_KEY)
            .ok()
            .flatten()
            .filter(|v| !v.trim().is_empty())
    }

    fn set_primary_bot_id(&self, id: Option<&str>) -> Result<(), ApiError> {
        match id.map(str::trim).filter(|v| !v.is_empty()) {
            Some(value) => self
                .db
                .kv()
                .set(crate::storage::PRIMARY_BOT_ID_KEY, value)
                .map_err(api_error),
            // Clearing removes the key entirely (absent = no primary).
            None => self
                .db
                .kv()
                .delete(crate::storage::PRIMARY_BOT_ID_KEY)
                .map(|_| ())
                .map_err(api_error),
        }
    }

    fn reconcile_stale_pending_dms(&self, now: i64, max_age_secs: i64) -> usize {
        let cutoff = now.saturating_sub(max_age_secs);
        self.db
            .bot_groups()
            .resolve_stale_pending_dms(cutoff)
            .unwrap_or(0)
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
        self.db.sessions().list_messages(session_id).unwrap_or_default().into_iter().map(Into::into).collect()
    }

    fn prompt_messages(&self, session_id: &str, limit: usize, epoch: usize) -> Vec<ApiSessionMessage> {
        self.db
            .sessions()
            .message_tail(session_id, i64::try_from(limit).unwrap_or(-1), epoch as i64)
            .unwrap_or_default()
            .into_iter()
            .map(Into::into)
            .collect()
    }

    fn claim_session_messages(&self, from_session_id: &str, to_session_id: &str) -> bool {
        // One transaction in the session store (see
        // `SessionStore::claim_messages`): the move is atomic, so
        // two bots racing to claim the same legacy session cannot
        // both end up with a copy of it. Best-effort like every
        // session write here — a failure just leaves the legacy
        // history where it was.
        self.db
            .sessions()
            .claim_messages(from_session_id, to_session_id)
            .unwrap_or(false)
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

    fn claim_channel_seen_id(&self, channel: &str, id: &str) -> bool {
        // A2-W2-01: read→check→append→truncate→write under ONE KvStore
        // lock acquisition (see `KvStore::update_raw`), so two parallel
        // chats on this channel can no longer erase each other's claim.
        // Same kv key and JSON array shape as `channel_seen_ids`; the
        // cap mirrors `channel_runner::MAX_SEEN_IDS` (5000, newest
        // kept). A storage error degrades exactly like the old
        // mark_seen path (whose `set` error was ignored): the caller
        // proceeds as if it claimed the id.
        const MAX_SEEN_IDS: usize = 5000;
        let key = format!("channels.runner_seen.{channel}");
        let claimed = self.db.kv().update_raw(&key, |old| {
            let mut ids: Vec<String> = old
                .and_then(|raw| serde_json::from_str::<Vec<String>>(raw).ok())
                .unwrap_or_default();
            if ids.iter().any(|x| x == id) {
                return Ok((None, false));
            }
            ids.push(id.to_string());
            if ids.len() > MAX_SEEN_IDS {
                let excess = ids.len() - MAX_SEEN_IDS;
                ids.drain(..excess);
            }
            let raw = serde_json::to_string(&ids)?;
            Ok((Some(raw), true))
        });
        claimed.unwrap_or(true)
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
        // A2-W2-03: flip `enabled` inside the blob under ONE kv lock
        // instead of a get→mutate→set across separate acquisitions.
        let key = plugin_key(name);
        let found = self
            .db
            .kv()
            .update_json::<ApiPluginMeta, bool, _>(&key, |plugin| match plugin {
                None => Ok((None, false)),
                Some(mut plugin) => {
                    plugin.enabled = true;
                    Ok((Some(plugin), true))
                }
            })
            .map_err(api_error)?;
        if !found {
            return Err(ApiError::NotFound(format!("plugin '{name}' not found")));
        }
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
        // A2-W2-03: read→mutate→write of the disabled-tools set under
        // ONE kv lock (raw primitive: like the old code, a missing or
        // corrupt blob reads as the empty set). Two concurrent
        // disable calls for distinct tools both survive now.
        let name = name.to_string();
        let _ = self.db.kv().update_raw(DISABLED_TOOLS_KEY, |old| {
            let mut set: BTreeSet<String> = old
                .and_then(|raw| serde_json::from_str::<Vec<String>>(raw).ok())
                .unwrap_or_default()
                .into_iter()
                .collect();
            if disabled {
                set.insert(name);
            } else {
                set.remove(&name);
            }
            let names: Vec<String> = set.into_iter().collect();
            let raw = serde_json::to_string(&names)?;
            Ok((Some(raw), ()))
        });
    }
}


#[cfg(test)]
#[path = "server_storage_tests.rs"]
mod tests;
