//! Default (no-op / in-memory) implementations of the [`super::state`] traits.
//!
//! These let the server boot and serve honest responses without any backend
//! wired: nothing is invented — unavailable pieces degrade exactly the way
//! `gateway/api.py` degrades (503 for chat, `running: false` for Ollama,
//! adapter-unavailable for Zalo, empty lists where Python answers empty).
//!
//! Sibling workers replace these with real implementations via [`AppState`].

use std::{
    collections::{BTreeSet, HashMap, HashSet, VecDeque},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Instant,
};

use serde_json::{Map, Value};

use super::file_providers::FileProviderRegistry;
use super::state::*;

// ---------------------------------------------------------------------------
// Harness: not configured
// ---------------------------------------------------------------------------

/// Stand-in harness used until a real brain is injected.
/// `run_turn` always fails with [`TurnError::NotConfigured`], so `/api/chat`
/// answers 503 `"agent brain not configured"` — mirroring Python's
/// `brain is None` branch.
pub(crate) use super::provider_defs::provider_defs;

pub struct NoHarness;

impl Harness for NoHarness {
    fn is_configured(&self) -> bool {
        false
    }

    fn run_turn(&self, _req: TurnRequest) -> BoxFuture<'_, Result<TurnResult, TurnError>> {
        Box::pin(async { Err(TurnError::NotConfigured) })
    }
}

// ---------------------------------------------------------------------------
// ToolRegistry: empty
// ---------------------------------------------------------------------------

/// Opt-in no-op tool registry: `list_tools` is empty and every `run_tool`
/// fails with `"tool not found: {name}"`. It mirrors Python's try/except
/// fallback when the environment is missing, and is useful for tests that
/// need the honest-empty state. [`AppState::with_defaults`] instead ships
/// the real built-in tools (see below).
pub struct EmptyToolRegistry;

impl ToolRegistry for EmptyToolRegistry {
    fn list_tools(&self) -> Vec<ToolInfo> {
        Vec::new()
    }

    fn run_tool(&self, name: &str, _args: &Map<String, Value>) -> BoxFuture<'_, Result<String, String>> {
        let name = name.to_string();
        Box::pin(async move { Err(format!("tool not found: {name}")) })
    }
}

// ---------------------------------------------------------------------------
// ProviderRegistry: static metadata, in-memory config
// ---------------------------------------------------------------------------

/// Static copy of Python's `PROVIDER_DEFS` (metadata only, no secrets).
pub struct StaticProviderRegistry {
    /// provider_id -> (api_key, model, base_url)
    configs: Mutex<HashMap<String, (String, String, String)>>,
    active: Mutex<Option<String>>,
}

impl StaticProviderRegistry {
    pub fn new() -> Self {
        Self { configs: Mutex::new(HashMap::new()), active: Mutex::new(None) }
    }
}

impl Default for StaticProviderRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl ProviderRegistry for StaticProviderRegistry {
    fn list_providers(&self) -> Vec<ProviderMeta> {
        provider_defs()
    }

    fn has_key(&self, id: &str) -> bool {
        self.configs
            .lock()
            .ok()
            .and_then(|c| c.get(id).map(|(k, _, _)| !k.trim().is_empty()))
            .unwrap_or(false)
    }

    fn active_provider(&self) -> Option<String> {
        self.active.lock().ok().and_then(|a| a.clone())
    }

    fn save_config(&self, cfg: ProviderConfig) -> Result<(), ProviderConfigError> {
        let defn = provider_defs()
            .into_iter()
            .find(|d| d.id == cfg.provider_id)
            .ok_or_else(|| ProviderConfigError::UnknownProvider(cfg.provider_id.clone()))?;
        let api_key = cfg.api_key.trim().to_string();
        let mut model = cfg.model.trim().to_string();
        let base_url = cfg.base_url.as_deref().unwrap_or("").trim().to_string();
        if defn.needs_key && api_key.is_empty() {
            return Err(ProviderConfigError::Invalid(format!(
                "{} requires an API key",
                defn.name
            )));
        }
        if model.is_empty() {
            model = defn.models.first().cloned().unwrap_or_default();
        }
        let base_url = if base_url.is_empty() { defn.default_base_url } else { base_url };
        if let Ok(mut configs) = self.configs.lock() {
            configs.insert(cfg.provider_id, (api_key, model, base_url));
        }
        Ok(())
    }

    fn test_connection(&self, id: &str) -> BoxFuture<'_, Result<(bool, String), String>> {
        let id = id.to_string();
        Box::pin(async move {
            // Honest default: without provider wiring we cannot probe.
            // (The real worker replaces this with per-provider HTTP probes.)
            if provider_defs().iter().any(|d| d.id == id) {
                Ok((false, "provider test not configured in this build".to_string()))
            } else {
                Err(format!("unknown provider: {id}"))
            }
        })
    }

    fn ollama_status(&self) -> BoxFuture<'_, OllamaStatus> {
        Box::pin(async move { probe_ollama().await })
    }
}

/// Probe the local Ollama daemon (`GET http://localhost:11434/api/tags`,
/// 3s timeout). Never fails: any error degrades to
/// `{running: false, models: []}` — mirroring `_check_ollama_status`.
pub(crate) async fn probe_ollama() -> OllamaStatus {
    let client = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(3))
        .build()
    {
        Ok(c) => c,
        Err(_) => return OllamaStatus { running: false, models: vec![] },
    };
    let resp = match client.get("http://localhost:11434/api/tags").send().await {
        Ok(r) => r,
        Err(_) => return OllamaStatus { running: false, models: vec![] },
    };
    if !resp.status().is_success() {
        return OllamaStatus { running: false, models: vec![] };
    }
    let data: Value = match resp.json().await {
        Ok(v) => v,
        Err(_) => return OllamaStatus { running: false, models: vec![] },
    };
    let mut models = Vec::new();
    if let Some(tags) = data.get("models").and_then(|m| m.as_array()) {
        for entry in tags {
            if let Some(name) = entry.get("name").and_then(|n| n.as_str()) {
                // "llama3.1:latest" -> "llama3.1"; keep non-latest tags.
                let (base, tag) = match name.split_once(':') {
                    Some((b, t)) => (b, t),
                    None => (name, ""),
                };
                if tag.is_empty() || tag == "latest" {
                    models.push(base.to_string());
                } else {
                    models.push(format!("{base}:{tag}"));
                }
            }
        }
    }
    OllamaStatus { running: true, models }
}

// ---------------------------------------------------------------------------
// Storage: in-memory bots / groups / marketplace state
// ---------------------------------------------------------------------------

#[derive(Default)]
struct MemoryInner {
    bots: HashMap<String, Bot>,
    groups: HashMap<(String, String), Group>,
    plugins: HashMap<String, PluginMeta>,
    disabled_tools: BTreeSet<String>,
    sessions: HashMap<String, SessionSummary>,
    session_messages: HashMap<String, Vec<SessionMessage>>,
    next_session_message: i64,
    next_bot: u64,
    bot_groups: HashMap<String, BotGroup>,
    bot_group_messages: HashMap<String, Vec<BotGroupMessage>>,
    bot_group_reactions: HashMap<String, Vec<String>>,
    bot_dms: HashMap<String, Vec<crate::groups::dm::BotDM>>,
    /// `None` = default ON. `Some(false)` = admin killed the switch.
    messaging_between_bots: Option<bool>,
    /// The roster's Primary Bot id (see `Storage::primary_bot_id`).
    /// `None` = no primary designated.
    primary_bot_id: Option<String>,
    sidebar_order: Vec<String>,
    sidebar_pins: Vec<String>,
    /// The user's stated location (see `Storage::user_location`).
    user_location: Option<String>,
    /// The auto-detected location record (see `Storage::user_location_auto`).
    user_location_auto: Option<crate::storage::UserLocationAuto>,
    /// `None` = default ON (absent = enabled).
    user_location_auto_enabled: Option<bool>,
    /// Raw attention-economy config JSON (see `Storage::attention_config_raw`).
    attention_config_raw: Option<String>,
    /// Raw Initiative-lite config JSON (see `Storage::initiative_config_raw`).
    initiative_config_raw: Option<String>,
    /// Raw Proactive Messages config JSON (see `Storage::proactive_config_raw`).
    proactive_config_raw: Option<String>,
    /// Per-session auto-compact watermarks (newest message id covered
    /// by the last compaction attempt).
    compact_watermarks: HashMap<String, i64>,
    /// Channel auto-reply runner: claimed inbound message ids per
    /// channel (oldest first), and per-chat pause deadlines
    /// (`(channel, chat_id)` → epoch seconds).
    channel_seen: HashMap<String, Vec<String>>,
    channel_pauses: HashMap<(String, String), i64>,
    /// Channel auto-reply runner: persisted poll cursors
    /// (`(channel, chat_id)` → newest processed platform message id).
    channel_cursors: HashMap<(String, String), String>,
    next_bot_group: u64,
    next_bot_group_msg: u64,
    next_bot_dm: u64,
}

/// In-memory storage. Groups start empty (Python only registers groups via
/// the message pipeline, never via the API — empty is the honest state).
pub struct MemoryStorage {
    inner: Mutex<MemoryInner>,
}

impl MemoryStorage {
    pub fn new() -> Self {
        Self { inner: Mutex::new(MemoryInner::default()) }
    }

}

impl Default for MemoryStorage {
    fn default() -> Self {
        Self::new()
    }
}

/// The last message of a group for the embedded `last_message`
/// preview. MemoryStorage stores messages in
/// insertion order and `list_bot_group_messages` returns them unsorted,
/// so `.last()` on the stored vec would be "last inserted", NOT the
/// last element under the `(created_at ASC, id ASC)` sort that defines
/// the preview invariant. Taking the maximum by `(created_at, id)`
/// yields exactly the sorted-last element — the same semantics the
/// SQLite probe (`ORDER BY created_at DESC, id DESC LIMIT 1`) has.
fn bot_group_last_message(messages: &[BotGroupMessage]) -> Option<BotGroupLastMessage> {
    messages
        .iter()
        .max_by(|a, b| {
            a.created_at
                .cmp(&b.created_at)
                .then_with(|| a.id.cmp(&b.id))
        })
        .map(|m| BotGroupLastMessage {
            id: m.id.clone(),
            bot_id: m.bot_id.clone(),
            bot_name: m.bot_name.clone(),
            text: m.text.clone(),
            created_at: m.created_at,
        })
}

/// Recompute a group's embedded `last_message` from its stored messages.
/// The value stored inside `bot_groups` is not authoritative (messages
/// are appended without touching the group row), so `list_bot_groups` /
/// `get_bot_group` always refresh it here.
fn with_last_message(inner: &MemoryInner, mut group: BotGroup) -> BotGroup {
    group.last_message = inner
        .bot_group_messages
        .get(&group.id)
        .and_then(|msgs| bot_group_last_message(msgs));
    group
}

impl Storage for MemoryStorage {
    fn list_bots(&self) -> Vec<Bot> {
        let inner = match self.inner.lock() {
            Ok(g) => g,
            Err(_) => return Vec::new(),
        };
        let mut bots: Vec<Bot> = inner.bots.values().cloned().collect();
        // Active bot first, then by name — mirrors Python's ORDER BY.
        bots.sort_by(|a, b| {
            b.is_active
                .cmp(&a.is_active)
                .then_with(|| a.name.cmp(&b.name))
                .then_with(|| a.id.cmp(&b.id))
        });
        bots
    }

    fn create_bot(&self, input: NewBot) -> Result<Bot, StorageError> {
        if input.name.trim().is_empty() {
            return Err(StorageError::Invalid("name is required".to_string()));
        }
        let mut inner = self.inner.lock().map_err(|_| {
            StorageError::Internal("failed to create bot".to_string())
        })?;
        inner.next_bot += 1;
        let id = format!("bot_{}_{}", now_epoch(), inner.next_bot);
        let now = now_iso();
        let bot = Bot {
            id: id.clone(),
            name: input.name.trim().to_string(),
            description: input.description,
            system_prompt: input.system_prompt,
            avatar_emoji: if input.avatar_emoji.is_empty() { "🤖".to_string() } else { input.avatar_emoji },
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
            // A new bot is born Super (see `server::super_agent`) —
            // same rule as SqliteStorage.
            initiative_enabled: Some(true),
            super_agent: Some(true),
            proactive_enabled: Some(true),
            created_at: now.clone(),
            updated_at: now,
            is_active: true,
        };
        inner.bots.insert(id, bot.clone());
        Ok(bot)
    }

    fn get_bot(&self, id: &str) -> Option<Bot> {
        self.inner.lock().ok()?.bots.get(id).cloned()
    }

    fn update_bot(&self, id: &str, patch: &Map<String, Value>) -> Result<Bot, StorageError> {
        if id.trim().is_empty() {
            return Err(StorageError::Invalid("bot_id must be a non-empty string".to_string()));
        }
        let mut inner = self.inner.lock().map_err(|_| {
            StorageError::Internal("failed to update bot".to_string())
        })?;
        let bot = inner
            .bots
            .get_mut(id)
            .ok_or_else(|| StorageError::NotFound(format!("bot not found: '{id}'")))?;

        let mut touched = false;
        for (key, value) in patch {
            match key.as_str() {
                "name" => {
                    let name = value.as_str().ok_or_else(|| {
                        StorageError::Invalid("name must be a non-empty string".to_string())
                    })?;
                    if name.trim().is_empty() {
                        return Err(StorageError::Invalid(
                            "name must be a non-empty string".to_string(),
                        ));
                    }
                    bot.name = name.trim().to_string();
                    touched = true;
                }
                "description" | "system_prompt" => {
                    let s = value.as_str().ok_or_else(|| {
                        StorageError::Invalid(format!("{key} must be a string"))
                    })?;
                    if key == "description" {
                        bot.description = s.to_string();
                    } else {
                        bot.system_prompt = s.to_string();
                    }
                    touched = true;
                }
                "avatar_emoji" => {
                    let s = value.as_str().ok_or_else(|| {
                        StorageError::Invalid("avatar_emoji must be a string".to_string())
                    })?;
                    bot.avatar_emoji = if s.is_empty() { "🤖".to_string() } else { s.to_string() };
                    touched = true;
                }
                "avatar_variant" => {
                    if value.is_null() {
                        bot.avatar_variant = None;
                    } else {
                        let s = value.as_str().ok_or_else(|| {
                            StorageError::Invalid("avatar_variant must be a string".to_string())
                        })?;
                        bot.avatar_variant =
                            normalize_avatar_variant(Some(s)).map_err(StorageError::Invalid)?;
                    }
                    touched = true;
                }
                "avatar_color" => {
                    if value.is_null() {
                        bot.avatar_color = None;
                    } else {
                        let s = value.as_str().ok_or_else(|| {
                            StorageError::Invalid("avatar_color must be a string".to_string())
                        })?;
                        bot.avatar_color =
                            normalize_avatar_color(Some(s)).map_err(StorageError::Invalid)?;
                    }
                    touched = true;
                }
                "allowed_tools" | "denied_tools" | "channel_bindings" | "skill_names"
                | "ssh_host_ids" | "external_agent_ids" => {
                    let list = normalize_str_list(value, key)
                        .map_err(StorageError::Invalid)?;
                    match key.as_str() {
                        "allowed_tools" => bot.allowed_tools = list,
                        "denied_tools" => bot.denied_tools = list,
                        "skill_names" => bot.skill_names = list,
                        "ssh_host_ids" => bot.ssh_host_ids = list,
                        "external_agent_ids" => bot.external_agent_ids = list,
                        _ => bot.channel_bindings = list,
                    }
                    touched = true;
                }
                "sender_allowlist" => {
                    // IDEA 2: owner-only admission config (this whole
                    // update path is the desktop API; bot tools have
                    // no route here).
                    bot.sender_allowlist =
                        super::admission::parse_allowed_senders(value)
                            .map_err(StorageError::Invalid)?;
                    touched = true;
                }
                "initiative_enabled" => {
                    // Initiative-lite per-bot override: JSON null
                    // clears back to "follow the global default".
                    if value.is_null() {
                        bot.initiative_enabled = None;
                    } else {
                        bot.initiative_enabled = Some(value.as_bool().ok_or_else(|| {
                            StorageError::Invalid(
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
                    // `initiative_enabled`.
                    if value.is_null() {
                        bot.super_agent = None;
                    } else {
                        bot.super_agent = Some(value.as_bool().ok_or_else(|| {
                            StorageError::Invalid(
                                "super_agent must be a boolean".to_string(),
                            )
                        })?);
                    }
                    touched = true;
                }
                "proactive_enabled" => {
                    // Proactive Messages per-bot override: JSON
                    // null clears back to "follow the Super
                    // fallback / global default".
                    if value.is_null() {
                        bot.proactive_enabled = None;
                    } else {
                        bot.proactive_enabled = Some(value.as_bool().ok_or_else(|| {
                            StorageError::Invalid(
                                "proactive_enabled must be a boolean".to_string(),
                            )
                        })?);
                    }
                    touched = true;
                }
                // Unknown fields are silently ignored, like Python.
                _ => {}
            }
        }
        if !touched {
            return Err(StorageError::Invalid("no updatable fields given".to_string()));
        }
        bot.updated_at = now_iso();
        Ok(bot.clone())
    }

    fn delete_bot(&self, id: &str) -> bool {
        if id.trim().is_empty() {
            return false;
        }
        self.inner
            .lock()
            .map(|mut inner| {
                let deleted = inner.bots.remove(id).is_some();
                if deleted {
                    // Drop the bot from every group's membership and clear
                    // a stale chief pointer (mirrors SqliteStorage).
                    for group in inner.bot_groups.values_mut() {
                        group.bot_ids.retain(|b| b != id);
                        if group.chief_bot_id.as_deref() == Some(id) {
                            group.chief_bot_id = None;
                        }
                    }
                    // Clear the Primary Bot designation if it pointed
                    // at this bot (mirrors SqliteStorage).
                    if inner.primary_bot_id.as_deref() == Some(id) {
                        inner.primary_bot_id = None;
                    }
                }
                deleted
            })
            .unwrap_or(false)
    }

    fn set_active_bot(&self, id: &str) -> bool {
        let id = id.trim();
        if id.is_empty() {
            return false;
        }
        let mut inner = match self.inner.lock() {
            Ok(g) => g,
            Err(_) => return false,
        };
        if !inner.bots.contains_key(id) {
            return false;
        }
        // All bots stay online; this only ensures the target is marked
        // active without touching the others.
        if let Some(bot) = inner.bots.get_mut(id) {
            bot.is_active = true;
        }
        true
    }

    fn active_bot(&self) -> Option<Bot> {
        self.inner
            .lock()
            .ok()?
            .bots
            .values()
            .find(|b| b.is_active)
            .cloned()
    }

    fn list_groups(&self) -> Vec<Group> {
        let inner = match self.inner.lock() {
            Ok(g) => g,
            Err(_) => return Vec::new(),
        };
        let mut groups: Vec<Group> = inner.groups.values().cloned().collect();
        groups.sort_by(|a, b| {
            a.channel
                .cmp(&b.channel)
                .then_with(|| a.group_id.cmp(&b.group_id))
        });
        groups
    }

    fn get_group(&self, channel: &str, group_id: &str) -> Option<Group> {
        self.inner
            .lock()
            .ok()?
            .groups
            .get(&(channel.to_string(), group_id.to_string()))
            .cloned()
    }

    fn set_group_muted(&self, channel: &str, group_id: &str, muted: bool) -> Result<(), StorageError> {
        let mut inner = self.inner.lock().map_err(|_| {
            StorageError::Internal("failed to update mute state".to_string())
        })?;
        let group = inner
            .groups
            .get_mut(&(channel.to_string(), group_id.to_string()))
            .ok_or_else(|| {
                StorageError::NotFound(format!("group not registered: {channel}/{group_id}"))
            })?;
        let mut settings = group.settings.as_object().cloned().unwrap_or_default();
        settings.insert("muted".to_string(), Value::Bool(muted));
        group.settings = Value::Object(settings);
        Ok(())
    }

    fn set_group_policy(
        &self,
        channel: &str,
        group_id: &str,
        policy: &Value,
    ) -> Result<Value, StorageError> {
        // Must be JSON-serializable (it always is as serde_json::Value).
        serde_json::to_string(policy)
            .map_err(|e| StorageError::Invalid(format!("policy is not JSON-serializable: {e}")))?;
        let mut inner = self.inner.lock().map_err(|_| {
            StorageError::Internal("failed to save policy".to_string())
        })?;
        let group = inner
            .groups
            .get_mut(&(channel.to_string(), group_id.to_string()))
            .ok_or_else(|| {
                StorageError::NotFound(format!(
                    "group not registered: channel='{channel}' group_id='{group_id}'"
                ))
            })?;
        group.policy = policy.clone();
        Ok(policy.clone())
    }

    fn create_bot_group(&self, name: &str, bot_ids: Vec<String>) -> Result<BotGroup, StorageError> {
        let name = name.trim();
        if name.is_empty() {
            return Err(StorageError::Invalid("name is required".to_string()));
        }
        let mut inner = self.inner.lock().map_err(|_| {
            StorageError::Internal("failed to create bot group".to_string())
        })?;
        for id in &bot_ids {
            if !inner.bots.contains_key(id) {
                return Err(StorageError::NotFound(format!("unknown bot_id: '{id}'")));
            }
        }
        inner.next_bot_group += 1;
        let id = format!("bgroup_{}_{}", now_epoch(), inner.next_bot_group);
        let now = now_epoch();
        let chief_bot_id = bot_ids.first().cloned();
        let group = BotGroup {
            id: id.clone(),
            name: name.to_string(),
            bot_ids,
            chief_bot_id,
            created_at: now,
            // A brand-new group has no messages yet.
            last_message: None,
            hidden: false,
        };
        inner.bot_groups.insert(id, group.clone());
        Ok(group)
    }

    fn list_bot_groups(&self) -> Vec<BotGroup> {
        let inner = match self.inner.lock() {
            Ok(g) => g,
            Err(_) => return Vec::new(),
        };
        let mut groups: Vec<BotGroup> = inner
            .bot_groups
            .values()
            .map(|g| with_last_message(&inner, g.clone()))
            .collect();
        groups.sort_by(|a, b| {
            a.created_at
                .cmp(&b.created_at)
                .then_with(|| a.id.cmp(&b.id))
        });
        groups
    }

    fn get_bot_group(&self, id: &str) -> Option<BotGroup> {
        let inner = self.inner.lock().ok()?;
        inner
            .bot_groups
            .get(id)
            .map(|g| with_last_message(&inner, g.clone()))
    }

    fn delete_bot_group(&self, id: &str) -> bool {
        if id.trim().is_empty() {
            return false;
        }
        self.inner
            .lock()
            .map(|mut inner| {
                inner.bot_group_messages.remove(id);
                inner.bot_groups.remove(id).is_some()
            })
            .unwrap_or(false)
    }

    fn clear_bot_group_messages(&self, id: &str) -> bool {
        if id.trim().is_empty() {
            return false;
        }
        self.inner
            .lock()
            .map(|mut inner| {
                if !inner.bot_groups.contains_key(id) {
                    return false;
                }
                if let Some(msgs) = inner.bot_group_messages.remove(id) {
                    for m in msgs {
                        inner.bot_group_reactions.remove(&m.id);
                    }
                }
                true
            })
            .unwrap_or(false)
    }

    fn add_bot_to_group(&self, group_id: &str, bot_id: &str) -> Result<BotGroup, StorageError> {
        let mut inner = self.inner.lock().map_err(|_| {
            StorageError::Internal("failed to update bot group".to_string())
        })?;
        if !inner.bots.contains_key(bot_id) {
            return Err(StorageError::NotFound(format!("unknown bot_id: '{bot_id}'")));
        }
        let group = inner
            .bot_groups
            .get_mut(group_id)
            .ok_or_else(|| StorageError::NotFound(format!("bot group not found: '{group_id}'")))?;
        if !group.bot_ids.iter().any(|b| b == bot_id) {
            group.bot_ids.push(bot_id.to_string());
            // First member becomes chief when none is set.
            if group.chief_bot_id.is_none() && group.bot_ids.len() == 1 {
                group.chief_bot_id = Some(bot_id.to_string());
            }
        }
        Ok(group.clone())
    }

    fn remove_bot_from_group(
        &self,
        group_id: &str,
        bot_id: &str,
    ) -> Result<BotGroup, StorageError> {
        let mut inner = self.inner.lock().map_err(|_| {
            StorageError::Internal("failed to update bot group".to_string())
        })?;
        let group = inner
            .bot_groups
            .get_mut(group_id)
            .ok_or_else(|| StorageError::NotFound(format!("bot group not found: '{group_id}'")))?;
        if !group.bot_ids.iter().any(|b| b == bot_id) {
            return Err(StorageError::NotFound(format!(
                "bot '{bot_id}' is not in group '{group_id}'"
            )));
        }
        group.bot_ids.retain(|b| b != bot_id);
        // Chief left: promote the first remaining member (or clear).
        if group.chief_bot_id.as_deref() == Some(bot_id) {
            group.chief_bot_id = group.bot_ids.first().cloned();
        }
        Ok(group.clone())
    }

    fn set_group_chief(&self, group_id: &str, bot_id: &str) -> Result<BotGroup, StorageError> {
        let mut inner = self.inner.lock().map_err(|_| {
            StorageError::Internal("failed to update bot group".to_string())
        })?;
        if !inner.bots.contains_key(bot_id) {
            return Err(StorageError::NotFound(format!("unknown bot_id: '{bot_id}'")));
        }
        let group = inner
            .bot_groups
            .get_mut(group_id)
            .ok_or_else(|| StorageError::NotFound(format!("bot group not found: '{group_id}'")))?;
        if !group.bot_ids.iter().any(|b| b == bot_id) {
            return Err(StorageError::NotFound(format!(
                "bot '{bot_id}' is not in group '{group_id}'"
            )));
        }
        group.chief_bot_id = Some(bot_id.to_string());
        Ok(group.clone())
    }

    fn set_bot_group_hidden(&self, group_id: &str, hidden: bool) -> Result<BotGroup, StorageError> {
        let mut inner = self.inner.lock().map_err(|_| {
            StorageError::Internal("failed to update bot group".to_string())
        })?;
        let stored = {
            let group = inner
                .bot_groups
                .get_mut(group_id)
                .ok_or_else(|| {
                    StorageError::NotFound(format!("bot group not found: '{group_id}'"))
                })?;
            group.hidden = hidden;
            group.clone()
        };
        Ok(with_last_message(&inner, stored))
    }

    fn add_bot_group_message(
        &self,
        group_id: &str,
        bot_id: &str,
        bot_name: &str,
        text: &str,
        meta: &GroupMessageMeta,
    ) -> Result<BotGroupMessage, StorageError> {
        let mut inner = self.inner.lock().map_err(|_| {
            StorageError::Internal("failed to add bot group message".to_string())
        })?;
        if !inner.bot_groups.contains_key(group_id) {
            return Err(StorageError::NotFound(format!(
                "bot group not found: '{group_id}'"
            )));
        }
        inner.next_bot_group_msg += 1;
        // Persist the turn trace with the message (persist-design §2.3d):
        // the flat fields on BotGroupMessage ARE the storage here, so
        // list_bot_group_messages returns them unchanged — parity with
        // the SQLite backend, whose columns map 1-1 onto these fields.
        // apply_meta normalizes at the boundary (§1.2), exactly like the
        // SQLite write path.
        let mut msg = BotGroupMessage {
            id: format!("bmsg_{}_{}", now_epoch(), inner.next_bot_group_msg),
            group_id: group_id.to_string(),
            bot_id: bot_id.to_string(),
            bot_name: bot_name.to_string(),
            text: text.to_string(),
            created_at: now_epoch(),
            reactions: Vec::new(),
            plan: Vec::new(),
            thought: None,
            narration: None,
            synthesis: false,
            dm_id: None,
            reply_to_id: None,
        };
        msg.apply_meta(meta);
        inner
            .bot_group_messages
            .entry(group_id.to_string())
            .or_default()
            .push(msg.clone());
        Ok(msg)
    }

    fn list_bot_group_messages(&self, group_id: &str) -> Vec<BotGroupMessage> {
        self.inner
            .lock()
            .map(|inner| {
                let reactions = &inner.bot_group_reactions;
                inner
                    .bot_group_messages
                    .get(group_id)
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|mut m| {
                        if let Some(emojis) = reactions.get(&m.id) {
                            m.reactions = emojis
                                .iter()
                                .map(|e| MessageReaction {
                                    emoji: e.clone(),
                                    count: 1,
                                    reacted: true,
                                })
                                .collect();
                        }
                        m
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn toggle_group_message_reaction(
        &self,
        message_id: &str,
        emoji: &str,
    ) -> Result<Vec<MessageReaction>, StorageError> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| StorageError::Internal("memory storage lock poisoned".to_string()))?;
        // The message must exist.
        let known = inner
            .bot_group_messages
            .values()
            .any(|msgs| msgs.iter().any(|m| m.id == message_id));
        if !known {
            return Err(StorageError::NotFound(format!(
                "group message not found: '{message_id}'"
            )));
        }
        let entry = inner
            .bot_group_reactions
            .entry(message_id.to_string())
            .or_default();
        if let Some(pos) = entry.iter().position(|e| e == emoji) {
            entry.remove(pos);
        } else {
            entry.push(emoji.to_string());
        }
        Ok(entry
            .iter()
            .map(|e| MessageReaction {
                emoji: e.clone(),
                count: 1,
                reacted: true,
            })
            .collect())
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
    ) -> Result<crate::groups::dm::BotDM, StorageError> {
        use crate::groups::dm::{BotDM, DmStatus};
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| StorageError::Internal("memory storage lock poisoned".to_string()))?;
        if let Some(gid) = group_id {
            if !inner.bot_groups.contains_key(gid) {
                return Err(StorageError::NotFound(format!(
                    "bot group not found: '{gid}'"
                )));
            }
        }
        inner.next_bot_dm += 1;
        let dm = BotDM {
            id: format!("bdm_test_{}", inner.next_bot_dm),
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
            // Real timestamp (was 0): the cold-DM daily caps count
            // initiations by `created_at`, and a 0 would make every
            // memory-backed DM invisible to them.
            created_at: now_epoch(),
            ack_text: None,
            ack_at: None,
            block_class: None,
            block_origin: None,
        };
        // Global DMs go under the "" key in the memory store.
        let key = group_id.unwrap_or("").to_string();
        inner
            .bot_dms
            .entry(key)
            .or_default()
            .push(dm.clone());
        Ok(dm)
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
    ) -> Result<crate::groups::dm::BotDM, StorageError> {
        use crate::groups::dm::{BotDM, DmStatus};
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| StorageError::Internal("memory storage lock poisoned".to_string()))?;
        inner.next_bot_dm += 1;
        // Metadata only, exactly like the SQLite store: the blocked
        // text is never written — task/context stay empty and the
        // only reason kept is the shield's class label + origin.
        let dm = BotDM {
            id: format!("bdm_test_{}", inner.next_bot_dm),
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
            created_at: now_epoch(),
            ack_text: None,
            ack_at: None,
            block_class: Some(block_class.to_string()),
            block_origin: Some(block_origin.to_string()),
        };
        // Refusal records are global rows (the "" key), so the
        // cold-DM caps count them like any other initiation.
        inner
            .bot_dms
            .entry(String::new())
            .or_default()
            .push(dm.clone());
        Ok(dm)
    }

    fn resolve_bot_dm(
        &self,
        dm_id: &str,
        reply: Option<&str>,
        status: crate::groups::dm::DmStatus,
    ) -> Result<bool, StorageError> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| StorageError::Internal("memory storage lock poisoned".to_string()))?;
        for dms in inner.bot_dms.values_mut() {
            if let Some(dm) = dms.iter_mut().find(|d| d.id == dm_id) {
                dm.reply = reply.map(|s| s.to_string());
                dm.status = status;
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn record_bot_dm_ack(
        &self,
        dm_id: &str,
        ack_text: &str,
        ack_at: i64,
    ) -> Result<bool, StorageError> {
        // Same first-writer-wins claim as the SQLite store.
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| StorageError::Internal("memory storage lock poisoned".to_string()))?;
        for dms in inner.bot_dms.values_mut() {
            if let Some(dm) = dms.iter_mut().find(|d| d.id == dm_id) {
                if dm.ack_text.is_some() {
                    return Ok(false);
                }
                dm.ack_text = Some(ack_text.to_string());
                dm.ack_at = Some(ack_at);
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn update_dm_marker_text(
        &self,
        group_id: &str,
        dm_id: &str,
        text: &str,
    ) -> Result<bool, StorageError> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| StorageError::Internal("memory storage lock poisoned".to_string()))?;
        if let Some(messages) = inner.bot_group_messages.get_mut(group_id) {
            if let Some(m) = messages
                .iter_mut()
                .find(|m| m.bot_id == "__dm__" && m.dm_id.as_deref() == Some(dm_id))
            {
                m.text = text.to_string();
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn list_bot_dms(&self, group_id: &str) -> Vec<crate::groups::dm::BotDM> {
        self.inner
            .lock()
            .map(|inner| {
                inner
                    .bot_dms
                    .get(group_id)
                    .cloned()
                    .unwrap_or_default()
            })
            .unwrap_or_default()
    }

    fn list_global_dms(&self) -> Vec<crate::groups::dm::BotDM> {
        self.inner
            .lock()
            .map(|inner| inner.bot_dms.get("").cloned().unwrap_or_default())
            .unwrap_or_default()
    }

    fn messaging_between_bots(&self) -> bool {
        self.inner
            .lock()
            .map(|inner| inner.messaging_between_bots.unwrap_or(true))
            .unwrap_or(true)
    }

    fn set_messaging_between_bots(&self, enabled: bool) -> Result<(), StorageError> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| StorageError::Internal("memory storage lock poisoned".to_string()))?;
        inner.messaging_between_bots = Some(enabled);
        Ok(())
    }

    fn primary_bot_id(&self) -> Option<String> {
        self.inner
            .lock()
            .map(|inner| inner.primary_bot_id.clone())
            .unwrap_or_default()
    }

    fn set_primary_bot_id(&self, id: Option<&str>) -> Result<(), StorageError> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| StorageError::Internal("memory storage lock poisoned".to_string()))?;
        inner.primary_bot_id = id
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string);
        Ok(())
    }

    fn reconcile_stale_pending_dms(&self, now: i64, max_age_secs: i64) -> usize {
        use crate::groups::dm::DmStatus;
        let cutoff = now.saturating_sub(max_age_secs);
        self.inner
            .lock()
            .map(|mut inner| {
                let mut resolved = 0;
                for dms in inner.bot_dms.values_mut() {
                    for dm in dms.iter_mut() {
                        if dm.status == DmStatus::Pending && dm.created_at <= cutoff {
                            dm.status = DmStatus::Timeout;
                            resolved += 1;
                        }
                    }
                }
                resolved
            })
            .unwrap_or(0)
    }

    fn sidebar_order(&self) -> Vec<String> {
        self.inner
            .lock()
            .map(|inner| inner.sidebar_order.clone())
            .unwrap_or_default()
    }

    fn set_sidebar_order(&self, order: Vec<String>) -> Result<(), StorageError> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| StorageError::Internal("memory storage lock poisoned".to_string()))?;
        inner.sidebar_order = order;
        Ok(())
    }

    fn sidebar_pins(&self) -> Vec<String> {
        self.inner
            .lock()
            .map(|inner| inner.sidebar_pins.clone())
            .unwrap_or_default()
    }

    fn set_sidebar_pins(&self, pins: Vec<String>) -> Result<(), StorageError> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| StorageError::Internal("memory storage lock poisoned".to_string()))?;
        inner.sidebar_pins = pins;
        Ok(())
    }

    fn user_location(&self) -> Option<String> {
        self.inner
            .lock()
            .map(|inner| inner.user_location.clone())
            .unwrap_or_default()
    }

    fn set_user_location(&self, location: Option<&str>) -> Result<(), StorageError> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| StorageError::Internal("memory storage lock poisoned".to_string()))?;
        inner.user_location = location
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string);
        Ok(())
    }

    fn user_location_auto(&self) -> Option<crate::storage::UserLocationAuto> {
        self.inner
            .lock()
            .map(|inner| inner.user_location_auto.clone())
            .unwrap_or_default()
    }

    fn set_user_location_auto(
        &self,
        record: Option<&crate::storage::UserLocationAuto>,
    ) -> Result<(), StorageError> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| StorageError::Internal("memory storage lock poisoned".to_string()))?;
        inner.user_location_auto = record.cloned();
        Ok(())
    }

    fn user_location_auto_enabled(&self) -> bool {
        self.inner
            .lock()
            .map(|inner| inner.user_location_auto_enabled.unwrap_or(true))
            .unwrap_or(true)
    }

    fn set_user_location_auto_enabled(&self, enabled: bool) -> Result<(), StorageError> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| StorageError::Internal("memory storage lock poisoned".to_string()))?;
        inner.user_location_auto_enabled = Some(enabled);
        Ok(())
    }

    fn attention_config_raw(&self) -> Option<String> {
        self.inner
            .lock()
            .map(|inner| inner.attention_config_raw.clone())
            .unwrap_or_default()
    }

    fn set_attention_config_raw(&self, raw: Option<&str>) -> Result<(), StorageError> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| StorageError::Internal("memory storage lock poisoned".to_string()))?;
        inner.attention_config_raw = raw.map(str::to_string);
        Ok(())
    }

    fn initiative_config_raw(&self) -> Option<String> {
        self.inner
            .lock()
            .map(|inner| inner.initiative_config_raw.clone())
            .unwrap_or_default()
    }

    fn set_initiative_config_raw(&self, raw: Option<&str>) -> Result<(), StorageError> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| StorageError::Internal("memory storage lock poisoned".to_string()))?;
        inner.initiative_config_raw = raw.map(str::to_string);
        Ok(())
    }

    fn proactive_config_raw(&self) -> Option<String> {
        self.inner
            .lock()
            .map(|inner| inner.proactive_config_raw.clone())
            .unwrap_or_default()
    }

    fn set_proactive_config_raw(&self, raw: Option<&str>) -> Result<(), StorageError> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| StorageError::Internal("memory storage lock poisoned".to_string()))?;
        inner.proactive_config_raw = raw.map(str::to_string);
        Ok(())
    }

    fn compact_watermark(&self, session_id: &str) -> Option<i64> {
        self.inner
            .lock()
            .map(|inner| inner.compact_watermarks.get(session_id).copied())
            .unwrap_or_default()
    }

    fn set_compact_watermark(
        &self,
        session_id: &str,
        message_id: i64,
    ) -> Result<(), StorageError> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| StorageError::Internal("memory storage lock poisoned".to_string()))?;
        inner.compact_watermarks.insert(session_id.to_string(), message_id);
        Ok(())
    }

    fn channel_seen_ids(&self, channel: &str) -> Vec<String> {
        self.inner
            .lock()
            .map(|inner| inner.channel_seen.get(channel).cloned().unwrap_or_default())
            .unwrap_or_default()
    }

    fn set_channel_seen_ids(
        &self,
        channel: &str,
        ids: Vec<String>,
    ) -> Result<(), StorageError> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| StorageError::Internal("memory storage lock poisoned".to_string()))?;
        inner.channel_seen.insert(channel.to_string(), ids);
        Ok(())
    }

    fn claim_channel_seen_id(&self, channel: &str, id: &str) -> bool {
        // A2-W2-01 follow-up: the trait default is check-then-insert
        // across `channel_seen_ids` / `set_channel_seen_ids`, which lock
        // `inner` separately — two parallel chats could both observe the
        // id as unclaimed. MemoryStorage is the production fallback when
        // SQLite cannot be opened, so it takes the same single-lock
        // claim as SqliteStorage: check + append + cap under ONE lock.
        // Same stored shape and 5000 cap (newest kept) as the default.
        const MAX_SEEN_IDS: usize = 5000;
        let mut inner = match self.inner.lock() {
            Ok(g) => g,
            // Degrade like SqliteStorage's claim: proceed as if claimed
            // rather than dropping the message.
            Err(_) => return true,
        };
        let ids = inner.channel_seen.entry(channel.to_string()).or_default();
        if ids.iter().any(|x| x == id) {
            return false;
        }
        ids.push(id.to_string());
        if ids.len() > MAX_SEEN_IDS {
            let excess = ids.len() - MAX_SEEN_IDS;
            ids.drain(..excess);
        }
        true
    }

    fn channel_pause_until(&self, channel: &str, chat_id: &str) -> Option<i64> {
        self.inner
            .lock()
            .map(|inner| {
                inner
                    .channel_pauses
                    .get(&(channel.to_string(), chat_id.to_string()))
                    .copied()
            })
            .unwrap_or_default()
    }

    fn set_channel_pause_until(
        &self,
        channel: &str,
        chat_id: &str,
        until: i64,
    ) -> Result<(), StorageError> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| StorageError::Internal("memory storage lock poisoned".to_string()))?;
        inner
            .channel_pauses
            .insert((channel.to_string(), chat_id.to_string()), until);
        Ok(())
    }

    fn channel_poll_cursor(&self, channel: &str, chat_id: &str) -> Option<String> {
        self.inner
            .lock()
            .map(|inner| {
                inner
                    .channel_cursors
                    .get(&(channel.to_string(), chat_id.to_string()))
                    .cloned()
            })
            .unwrap_or_default()
    }

    fn set_channel_poll_cursor(
        &self,
        channel: &str,
        chat_id: &str,
        cursor: &str,
    ) -> Result<(), StorageError> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| StorageError::Internal("memory storage lock poisoned".to_string()))?;
        inner.channel_cursors.insert(
            (channel.to_string(), chat_id.to_string()),
            cursor.to_string(),
        );
        Ok(())
    }

    fn plugins(&self) -> Vec<PluginMeta> {
        self.inner
            .lock()
            .map(|inner| {
                let mut v: Vec<PluginMeta> = inner.plugins.values().cloned().collect();
                v.sort_by(|a, b| a.name.cmp(&b.name));
                v
            })
            .unwrap_or_default()
    }

    fn list_sessions(&self) -> Vec<SessionSummary> {
        let inner = match self.inner.lock() {
            Ok(g) => g,
            Err(_) => return Vec::new(),
        };
        let mut sessions: Vec<SessionSummary> = inner.sessions.values().cloned().collect();
        // Most recently active first, mirroring the SQLite store's ORDER BY.
        sessions.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| a.id.cmp(&b.id))
        });
        sessions
    }

    fn touch_session(&self, session_id: &str) {
        let session_id = session_id.trim();
        if session_id.is_empty() {
            return;
        }
        if let Ok(mut inner) = self.inner.lock() {
            let now = now_iso();
            match inner.sessions.get_mut(session_id) {
                Some(s) => s.updated_at = now,
                None => {
                    let title: String = session_id.chars().take(100).collect();
                    inner.sessions.insert(
                        session_id.to_string(),
                        SessionSummary {
                            id: session_id.to_string(),
                            title,
                            created_at: now.clone(),
                            updated_at: now,
                            message_count: 0,
                        },
                    );
                }
            }
        }
    }

    fn append_session_message(&self, session_id: &str, role: &str, content: &str) {
        let session_id = session_id.trim();
        if session_id.is_empty() || content.trim().is_empty() {
            return;
        }
        if let Ok(mut inner) = self.inner.lock() {
            inner.next_session_message += 1;
            let msg = SessionMessage {
                id: inner.next_session_message,
                role: role.to_string(),
                content: content.to_string(),
                created_at: now_epoch(),
            };
            inner
                .session_messages
                .entry(session_id.to_string())
                .or_default()
                .push(msg);
        }
    }

    fn list_session_messages(&self, session_id: &str) -> Vec<SessionMessage> {
        self.inner
            .lock()
            .map(|inner| {
                inner
                    .session_messages
                    .get(session_id.trim())
                    .cloned()
                    .unwrap_or_default()
            })
            .unwrap_or_default()
    }

    fn claim_session_messages(&self, from_session_id: &str, to_session_id: &str) -> bool {
        // Same claim semantics as the SQLite store, under the one
        // inner lock: the move happens only when the target has no
        // messages and the source has some, so exactly one claim
        // wins a legacy session.
        let from = from_session_id.trim();
        let to = to_session_id.trim();
        if from.is_empty() || to.is_empty() || from == to {
            return false;
        }
        if let Ok(mut inner) = self.inner.lock() {
            let target_has = inner
                .session_messages
                .get(to)
                .is_some_and(|msgs| !msgs.is_empty());
            if target_has {
                return false;
            }
            let Some(msgs) = inner.session_messages.remove(from) else {
                return false;
            };
            if msgs.is_empty() {
                inner.session_messages.insert(from.to_string(), msgs);
                return false;
            }
            inner.session_messages.insert(to.to_string(), msgs);
            if let Some(mut summary) = inner.sessions.remove(from) {
                summary.id = to.to_string();
                inner.sessions.entry(to.to_string()).or_insert(summary);
            }
            return true;
        }
        false
    }

    fn clear_session_messages(&self, session_id: &str) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.session_messages.remove(session_id.trim());
        }
    }

    fn enable_plugin(&self, name: &str) -> Result<(), StorageError> {
        let mut inner = self.inner.lock().map_err(|_| {
            StorageError::Internal(format!("could not enable plugin '{name}'"))
        })?;
        let plugin = inner
            .plugins
            .get_mut(name)
            .ok_or_else(|| StorageError::NotFound(format!("plugin '{name}' not found")))?;
        plugin.enabled = true;
        Ok(())
    }

    fn install_plugin(&self, meta: &PluginMeta) -> Result<(), StorageError> {
        let mut inner = self.inner.lock().map_err(|_| {
            StorageError::Internal(format!("could not install plugin '{}'", meta.name))
        })?;
        inner.plugins.insert(meta.name.clone(), meta.clone());
        Ok(())
    }

    fn uninstall_plugin(&self, name: &str) -> bool {
        self.inner
            .lock()
            .map(|mut inner| inner.plugins.remove(name).is_some())
            .unwrap_or(false)
    }

    fn disabled_tools(&self) -> BTreeSet<String> {
        self.inner
            .lock()
            .map(|inner| inner.disabled_tools.clone())
            .unwrap_or_default()
    }

    fn set_tool_disabled(&self, name: &str, disabled: bool) {
        if let Ok(mut inner) = self.inner.lock() {
            if disabled {
                inner.disabled_tools.insert(name.to_string());
            } else {
                inner.disabled_tools.remove(name);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Updater: real GitHub check
// ---------------------------------------------------------------------------

/// Release-notes truncation, mirroring Python's `RELEASE_NOTES_LIMIT`.
const RELEASE_NOTES_LIMIT: usize = 2000;

/// Real update checker: `GET https://api.github.com/repos/TheOwlOps/Boom/releases/latest`
/// with a 10s timeout (Python: `version.check_github_update`). Any failure is
/// returned as `Err` so the route can answer 502 honestly — never fabricated.
pub struct GithubUpdater {
    pub repo: String,
    pub current_version: String,
}

impl GithubUpdater {
    pub fn new(current_version: impl Into<String>) -> Self {
        Self {
            repo: "TheOwlOps/Boom".to_string(),
            current_version: current_version.into(),
        }
    }
}

impl Updater for GithubUpdater {
    fn check(&self) -> BoxFuture<'_, Result<UpdateInfo, String>> {
        let repo = self.repo.clone();
        let current = self.current_version.clone();
        Box::pin(async move {
            let client = reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(10))
                .build()
                .map_err(|e| format!("update check failed: {e}"))?;
            let url = format!("https://api.github.com/repos/{repo}/releases/latest");
            let resp = client
                .get(&url)
                .header("Accept", "application/vnd.github+json")
                .header("User-Agent", "boom-updater")
                .send()
                .await
                .map_err(|e| format!("Network error contacting GitHub: {e}"))?;
            if !resp.status().is_success() {
                return Err(format!("GitHub API returned HTTP {}", resp.status()));
            }
            let payload: Value = resp
                .json()
                .await
                .map_err(|e| format!("Invalid JSON from GitHub API: {e}"))?;
            let tag = payload
                .get("tag_name")
                .and_then(|t| t.as_str())
                .ok_or_else(|| "GitHub API response missing tag_name".to_string())?;
            let latest = tag.strip_prefix('v').or_else(|| tag.strip_prefix('V')).unwrap_or(tag);
            let has_update = compare_versions(latest, &current) > 0;
            let notes = payload
                .get("body")
                .and_then(|b| b.as_str())
                .unwrap_or("");
            let mut notes = notes.to_string();
            if notes.len() > RELEASE_NOTES_LIMIT {
                notes.truncate(RELEASE_NOTES_LIMIT);
            }
            Ok(UpdateInfo {
                has_update,
                current_version: current,
                latest_version: latest.to_string(),
                download_url: payload
                    .get("html_url")
                    .and_then(|u| u.as_str())
                    .unwrap_or("")
                    .to_string(),
                release_notes: notes,
                published_at: payload
                    .get("published_at")
                    .and_then(|p| p.as_str())
                    .unwrap_or("")
                    .to_string(),
            })
        })
    }
}

/// Numeric dot-separated version comparison (Python: `version.compare_versions`).
fn compare_versions(a: &str, b: &str) -> i32 {
    let parse = |v: &str| {
        v.split('.')
            .map(|p| p.chars().take_while(|c| c.is_ascii_digit()).collect::<String>())
            .map(|p| p.parse::<u64>().unwrap_or(0))
            .collect::<Vec<_>>()
    };
    let (mut av, mut bv) = (parse(a), parse(b));
    let n = av.len().max(bv.len());
    av.resize(n, 0);
    bv.resize(n, 0);
    for (x, y) in av.iter().zip(bv.iter()) {
        if x != y {
            return if x > y { 1 } else { -1 };
        }
    }
    0
}

/// Build a provider client from the currently-active provider config in
/// `$BOOM_HOME/providers.json`, re-read on every call so a config saved
/// after startup (via `POST /api/providers/config`) takes effect without
/// a restart.
///
/// [`FileProviderRegistry`] exposes no accessor for the stored api_key /
/// model / base_url, so this reads the registry's own file
/// ([`FileProviderRegistry::path`]) following the same document shape
/// (`{"active", "providers": {id: {"api_key","model","base_url"}}}`).
/// Missing file / no active provider / unknown provider id → the factory
/// fails, which [`crate::wiring::WiredHarness`] maps to unconfigured
/// (route answers 503) — never a fabricated client.
fn client_from_active_config(
    providers: &FileProviderRegistry,
) -> Result<crate::wiring::ActiveClient, crate::providers::ProviderError> {
    use crate::providers::ProviderError;
    let raw = std::fs::read_to_string(providers.path()).map_err(|e| {
        ProviderError::MissingKey(format!(
            "cannot read providers.json at {}: {e}",
            providers.path().display()
        ))
    })?;
    let doc: Value = serde_json::from_str(&raw).map_err(|e| {
        ProviderError::MissingKey(format!("providers.json is not valid JSON: {e}"))
    })?;
    let active = doc.get("active").and_then(Value::as_str).ok_or_else(|| {
        ProviderError::MissingKey(
            "no active provider set in providers.json (save a provider in Settings → Providers)".to_string(),
        )
    })?;
    client_from_provider_entry(providers, &doc, active, None)
}

/// The model a provider entry will use: the override when given, else
/// the saved model, else the provider's first listed model (never empty
/// when the provider is known — an empty model must not hit the wire).
fn resolve_entry_model(doc: &Value, provider_id: &str, model_override: Option<&str>) -> String {
    let entry = doc.get("providers").and_then(|p| p.get(provider_id));
    let saved = entry
        .and_then(|e| e.get("model"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let model = model_override
        .map(|m| m.trim().to_string())
        .filter(|m| !m.is_empty())
        .unwrap_or(saved);
    if model.trim().is_empty() {
        provider_defs()
            .into_iter()
            .find(|d| d.id == provider_id)
            .and_then(|d| d.models.first().cloned())
            .unwrap_or_default()
    } else {
        model
    }
}

/// Build ONE provider client from its providers.json entry (no combo
/// resolution — combo members are built through here so a combo can
/// never recurse into itself). Returns (client, model used, effort).
pub(crate) fn build_single_client(
    doc: &Value,
    provider_id: &str,
    model_override: Option<&str>,
) -> Result<
    (
        Box<dyn crate::providers::LlmClient>,
        String,
        Option<crate::providers::EffortLevel>,
    ),
    crate::providers::ProviderError,
> {
    use crate::providers::{ProviderConfig, ProviderError};
    let entry = doc.get("providers").and_then(|p| p.get(provider_id)).ok_or_else(|| {
        ProviderError::MissingKey(format!(
            "provider '{provider_id}' has no entry in providers.json"
        ))
    })?;
    let field = |key: &str| {
        entry
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string()
    };
    let api_key = field("api_key");
    let model = resolve_entry_model(doc, provider_id, model_override);
    let mut cfg = ProviderConfig::new(provider_id, &model);
    if !api_key.is_empty() {
        cfg = cfg.with_api_key(api_key);
    }
    let base_url = field("base_url");
    if !base_url.is_empty() {
        cfg = cfg.with_base_url(base_url);
    }
    // Per-provider effort (Settings → Providers). Absent/unknown → None
    // (provider default, nothing sent on the wire).
    let effort = entry
        .get("effort")
        .and_then(serde_json::Value::as_str)
        .and_then(crate::providers::EffortLevel::parse);
    // Every LLM call goes through boom_proxy (logging, retry, rate
    // limiting) — transparent to the harness.
    let client = crate::providers::from_config(&cfg).map(crate::proxy::wrap)?;
    Ok((client, model, effort))
}

/// Build a client for a specific provider (per-bot override) with an
/// optional model override. `model_override` = the bot's own model;
/// `None` = use the provider's saved model.
///
/// When the resolved model names a combo (combos.json), the client is
/// a [`crate::proxy::combo_client::ComboClient`] over the combo's
/// members — fallback/cooldown then apply to every LLM call of the
/// turn, exactly like 9Router. Members that fail to build are skipped;
/// if none build, the first error is returned.
pub(crate) fn client_from_provider_entry(
    providers: &FileProviderRegistry,
    doc: &Value,
    provider_id: &str,
    model_override: Option<&str>,
) -> Result<crate::wiring::ActiveClient, crate::providers::ProviderError> {
    use crate::providers::ProviderError;
    let _ = providers;
    let model = resolve_entry_model(doc, provider_id, model_override);
    if let Some(combo) = crate::proxy::combo::find_combo(&model) {
        let mut members: Vec<(
            crate::proxy::combo::ComboMember,
            std::sync::Arc<dyn crate::providers::LlmClient>,
        )> = Vec::new();
        let mut first_err: Option<ProviderError> = None;
        for member in &combo.members {
            match build_single_client(doc, &member.provider_id, Some(&member.model)) {
                Ok((client, _, _)) => {
                    members.push((member.clone(), std::sync::Arc::from(client)));
                }
                Err(e) => {
                    eprintln!(
                        "boom: combo '{}' member '{}/{}' unavailable: {e}",
                        combo.name, member.provider_id, member.model
                    );
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
            }
        }
        if members.is_empty() {
            return Err(first_err.unwrap_or_else(|| {
                ProviderError::MissingKey(format!(
                    "combo '{model}' has no usable members"
                ))
            }));
        }
        let effort = doc
            .get("providers")
            .and_then(|p| p.get(provider_id))
            .and_then(|e| e.get("effort"))
            .and_then(serde_json::Value::as_str)
            .and_then(crate::providers::EffortLevel::parse);
        let client = crate::proxy::combo_client::ComboClient::new(combo, members);
        return Ok(crate::wiring::ActiveClient {
            client: Box::new(client),
            provider_id: provider_id.to_string(),
            model,
            effort,
        });
    }
    let (client, model_used, effort) = build_single_client(doc, provider_id, model_override)?;
    Ok(crate::wiring::ActiveClient {
        client,
        provider_id: provider_id.to_string(),
        model: model_used,
        effort,
    })
}

/// Read providers.json and build a client for a specific provider.
/// Used for per-bot provider overrides.
pub(crate) fn client_for_provider(
    providers: &FileProviderRegistry,
    provider_id: &str,
    model_override: Option<&str>,
) -> Result<crate::wiring::ActiveClient, crate::providers::ProviderError> {
    use crate::providers::ProviderError;
    let raw = std::fs::read_to_string(providers.path()).map_err(|e| {
        ProviderError::MissingKey(format!(
            "cannot read providers.json at {}: {e}",
            providers.path().display()
        ))
    })?;
    let doc: Value = serde_json::from_str(&raw).map_err(|e| {
        ProviderError::MissingKey(format!("providers.json is not valid JSON: {e}"))
    })?;
    client_from_provider_entry(providers, &doc, provider_id, model_override)
}

/// The active provider's saved model, for [`crate::wiring::WiredHarness::new`].
/// `None` when no provider is configured yet — the harness then falls back
/// to the freshly-built client's `default_model()` on every turn.
fn active_model(providers: &FileProviderRegistry) -> Option<String> {
    let raw = std::fs::read_to_string(providers.path()).ok()?;
    let doc: Value = serde_json::from_str(&raw).ok()?;
    let active = doc.get("active")?.as_str()?;
    let model = doc
        .get("providers")?
        .get(active)?
        .get("model")?
        .as_str()?
        .trim();
    if model.is_empty() {
        None
    } else {
        Some(model.to_string())
    }
}

// ---------------------------------------------------------------------------
// AppState constructor
// ---------------------------------------------------------------------------

impl AppState {
    /// Build state with all default implementations. The tool registry ships
    /// the real built-in tools ([`crate::wiring::ServerToolRegistry`] over
    /// [`crate::tools::ToolRegistry::with_builtins`]), so `/api/tools` and
    /// the marketplace catalog are populated out of the box; sibling workers
    /// replace the remaining fields with their real backends.
    pub fn with_defaults() -> Self {
        Self::with_defaults_at_skills_dir(default_skills_dir())
    }

    pub fn with_defaults_at_skills_dir(skills_dir: Option<PathBuf>) -> Self {
        let version = env!("CARGO_PKG_VERSION").to_string();
        let mut tool_reg = crate::tools::ToolRegistry::with_builtins();
        // Connector tools (Gmail, Calendar, Drive, GitHub, Spotify, …).
        // Each tool fails with a clear "not connected" message when its
        // connector has no stored credential; no network traffic at startup.
        crate::connectors::ConnectorRegistry::new().register_all_tools(&mut tool_reg);
        // MCP servers ($BOOM_HOME/mcp.json): their tools appear as
        // `mcp_<server>_<tool>` once the background refresh lists them.
        // No subprocess is spawned here — refresh() runs in the background
        // and each server starts lazily, so startup never blocks on npx.
        let mcp = boom_mcp::McpManager::new();
        tool_reg.set_mcp_manager(mcp.clone());
        if tokio::runtime::Handle::try_current().is_ok() {
            let mcp_bg = mcp.clone();
            tokio::spawn(async move {
                let _ = mcp_bg.refresh().await;
            });
        }
        let builtins = Arc::new(tool_reg);
        // File-backed so provider configs survive restarts (Python
        // parity: $BOOM_HOME/providers.json, 0600). The in-memory
        // StaticProviderRegistry remains available for tests.
        let providers = Arc::new(FileProviderRegistry::new());
        // Wire the real brain: the ReAct loop over the active provider
        // config (re-read from providers.json on every turn) and the
        // real built-in tools. With no provider configured the factory
        // fails, `is_configured()` is false, and /api/chat answers 503
        // "no LLM provider configured" until one is saved.
        let make_client: Arc<
            dyn Fn() -> Result<crate::wiring::ActiveClient, crate::providers::ProviderError>
                + Send
                + Sync,
        > = {
            let providers = providers.clone();
            Arc::new(move || client_from_active_config(&providers))
        };
        // Per-bot provider factory: a bot with its own provider_id/model
        // calls that provider instead of the global active one.
        let make_client_for: Arc<
            dyn Fn(&str, Option<&str>) -> Result<crate::wiring::ActiveClient, crate::providers::ProviderError>
                + Send
                + Sync,
        > = {
            let providers = providers.clone();
            Arc::new(move |pid: &str, model: Option<&str>| {
                client_for_provider(&providers, pid, model)
            })
        };
        let harness: Arc<dyn Harness> = Arc::new(
            crate::wiring::WiredHarness::new(
                make_client,
                active_model(&providers).unwrap_or_default(),
                builtins.clone(),
            )
            .with_client_for(make_client_for),
        );
        // SQLite-backed storage so bots/plugins/groups survive restarts.
        // Falls back to in-memory if the DB can't be opened (never crash).
        let storage: Arc<dyn Storage> =
            match crate::storage::server_storage::SqliteStorage::open_default() {
                Ok(s) => Arc::new(s),
                Err(e) => {
                    eprintln!("[boom-core] SQLite open failed ({}), using memory storage", e);
                    Arc::new(MemoryStorage::new())
                }
            };
        Self {
            harness,
            tools: Arc::new(crate::wiring::ServerToolRegistry::new(builtins)),
            providers: providers as Arc<dyn ProviderRegistry>,
            storage,
            updater: Arc::new(GithubUpdater::new(version.clone())),
            // Real channel connections: Telegram via the Bot API, persisted
            // to $BOOM_HOME/channels.json (0600). Other platforms report
            // `unsupported` honestly.
            channels: Arc::new(super::channels::FileChannelRegistry::new()),
            // BBP registry v2 (§7.2), additive beside the legacy
            // registry above: Telegram's adapter is registered from
            // the SAME resolution FileChannelRegistry::new() uses —
            // base dir `boom_home_dir()` (its `with_base_dir`
            // argument) and the Telegram API base `telegram::API_BASE`
            // (the base `with_base_dir` passes for Telegram) — so the
            // adapter reads the same StoredChannel file and talks to
            // the same API base as the legacy path.
            channel_adapters: Arc::new({
                let registry = super::channels::adapter::AdapterRegistry::new();
                registry.register_adapter(
                    "telegram",
                    Arc::new(super::channels::adapter::TelegramAdapter::new(
                        boom_home_dir(),
                        // Same base the legacy registry resolves
                        // (incl. the BOOM_TELEGRAM_API_BASE override).
                        super::channels::telegram_api_base(),
                    )),
                );
                // BBP P3 (additive): the Discord GATEWAY adapter,
                // registered beside Telegram with the same
                // resolution the legacy registry uses for Discord —
                // base dir `boom_home_dir()` and
                // `discord::API_BASE` — so it reads the same
                // StoredChannel file and verifies against the same
                // API base as the legacy REST-poll path, which stays
                // in place as the fallback (dual-stack).
                registry.register_adapter(
                    "discord",
                    Arc::new(super::channels::discord_gateway::DiscordAdapter::new(
                        boom_home_dir(),
                        super::channels::discord::API_BASE.to_string(),
                    )),
                );
                // BBP P4 (additive): the Slack SOCKET MODE adapter,
                // registered beside Discord with the same
                // resolution the legacy registry uses for Slack —
                // base dir `boom_home_dir()` and `slack::API_BASE`
                // — so it reads the same StoredChannel file (bot
                // token + `secrets["app_token"]`) and verifies
                // against the same API base as the legacy path,
                // which stays in place as the fallback (dual-stack:
                // the legacy 501 poll is unchanged).
                registry.register_adapter(
                    "slack",
                    Arc::new(super::channels::slack_socket::SlackAdapter::new(
                        boom_home_dir(),
                        super::channels::slack::API_BASE.to_string(),
                    )),
                );
                registry
            }),
            version,
            start: Instant::now(),
            skills_dir,
            log: Arc::new(Mutex::new(VecDeque::new())),
            turn: Arc::new(TurnLocks::new()),
            pool: Arc::new(crate::server::turn_pool::TurnPool::new()),
            daemon_wired: false,
            // Default; serve_on_port / spawn_server overwrite with the real
            // bound port before the router is built.
            api_port: super::resolve_port(),
            instance_id: uuid::Uuid::new_v4().simple().to_string(),
            mcp: mcp.clone(),
            tickets: {
                // One instance, also installed process-wide so the
                // trace sinks that never see AppState (digests,
                // broker audit, subagent jobs) join turns to this
                // very store — never a second instance of the file.
                let store = Arc::new(crate::server::tickets::TicketStore::production());
                crate::server::tickets::install_ticket_store(store.clone());
                store
            },
        }
    }
}

/// First existing directory among the candidates, in order.
fn first_existing_dir(candidates: &[PathBuf]) -> Option<PathBuf> {
    candidates.iter().find(|p| p.is_dir()).cloned()
}

/// Best-effort skills dir, mirroring Python's repo-root `skills/` scan.
///
/// Resolution order (first existing dir wins):
/// 1. `<cwd>/skills` — the historical behaviour; correct when the server
///    is started from the repo root (Python parity).
/// 2. `<exe>/skills`, `<exe>/../skills`, … (up to 4 levels up) — covers the
///    standalone binary (`target/debug/boom-core`) or the Tauri-embedded
///    server launched from any working directory.
/// 3. `$BOOM_HOME/skills` — for installs that ship skills with user data.
///
/// Missing everywhere → `None` → 0 skills (honest empty, never invented).
pub(crate) fn default_skills_dir() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("skills"));
    }
    if let Ok(exe) = std::env::current_exe() {
        let mut dir = exe.parent().map(std::path::Path::to_path_buf);
        for _ in 0..4 {
            match dir {
                Some(d) => {
                    candidates.push(d.join("skills"));
                    dir = d.parent().map(std::path::Path::to_path_buf);
                }
                None => break,
            }
        }
    }
    candidates.push(boom_home_dir().join("skills"));
    first_existing_dir(&candidates)
}

/// Marketplace tool-name set helper for [`split_marketplace_id`].
pub fn tool_name_set(tools: &[ToolInfo]) -> HashSet<String> {
    tools.iter().map(|t| t.name.clone()).collect()
}

/// Marketplace plugin map helper for [`split_marketplace_id`].
pub fn plugin_map(plugins: &[PluginMeta]) -> HashMap<String, PluginMeta> {
    plugins.iter().map(|p| (p.name.clone(), p.clone())).collect()
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn with_defaults_serves_all_30_builtin_tools() {
        let state = AppState::with_defaults();
        let tools = state.tools.list_tools();
        assert!(
            tools.len() >= 30,
            "expected at least the 30 built-in tools, got {}",
            tools.len()
        );
        // Names are unique; every tool has a non-empty description.
        // Every REGISTERED tool must resolve to its toolset group.
        // The dynamically served family — `list_mcp_servers` and the
        // `mcp_*` tools, resolved by `tools::ToolRegistry::get` only
        // while an MCP manager is attached — is never registered
        // under a toolset, so its ToolInfo group is empty by design
        // (the `/api/tools` route renders an empty group as "other").
        // Pinning that split keeps a registered tool that loses its
        // group a failure, without demanding a group the design
        // never assigned to dynamic tools.
        let mut names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(
            names.len(),
            tools.len(),
            "tool names must be unique (30 built-ins + connector tools)"
        );
        for t in &tools {
            assert!(!t.name.is_empty(), "tool name must not be empty");
            assert!(!t.description.is_empty(), "description empty for {}", t.name);
            let dynamic = t.name == "list_mcp_servers" || t.name.starts_with("mcp_");
            if dynamic {
                assert!(
                    t.group.is_empty(),
                    "dynamically served tool {} must not claim a toolset group",
                    t.name
                );
            } else {
                assert!(!t.group.is_empty(), "group unresolved for {}", t.name);
            }
        }
        let by_name: HashMap<_, _> = tools.iter().map(|t| (t.name.as_str(), t)).collect();
        // with_defaults attaches an MCP manager, so the dynamic
        // introspection tool must be listed (it is not a builtin —
        // the registry census stays at 159 without a manager).
        assert!(
            by_name.contains_key("list_mcp_servers"),
            "list_mcp_servers must be served under with_defaults"
        );
        assert_eq!(by_name["file_read"].group, "file");
        assert_eq!(by_name["shell_run"].group, "terminal");
        assert_eq!(by_name["http_get"].group, "web");
        assert_eq!(by_name["web_search"].group, "web");
        assert_eq!(by_name["json_parse"].group, "data");
        assert_eq!(by_name["date_now"].group, "system");
    }

    #[tokio::test]
    async fn with_defaults_run_tool_unknown_errors_clearly() {
        let state = AppState::with_defaults();
        let err = state.tools.run_tool("nope", &Map::new()).await.unwrap_err();
        assert!(
            err.contains("not found") && err.contains("nope"),
            "unexpected error message: {err}"
        );
    }

    #[tokio::test]
    async fn with_defaults_run_tool_executes_real_tool() {
        let state = AppState::with_defaults();
        let out = state
            .tools
            .run_tool("uuid_new", &Map::new())
            .await
            .expect("uuid_new must run");
        let parsed: Value = serde_json::from_str(&out).expect("result must be JSON");
        assert_eq!(parsed["uuid"].as_str().map(str::len), Some(36));
    }

    #[tokio::test]
    async fn with_defaults_run_tool_list_mcp_servers_answers() {
        // The dynamic counterpart of the census design: a bot on the
        // defaults state can call `list_mcp_servers` and get the
        // manager's truthful answer (a `servers` array — empty when
        // no MCP server is installed), never "tool not found".
        let state = AppState::with_defaults();
        let out = state
            .tools
            .run_tool("list_mcp_servers", &Map::new())
            .await
            .expect("list_mcp_servers must run under with_defaults");
        let parsed: Value = serde_json::from_str(&out).expect("result must be JSON");
        assert!(
            parsed["servers"].is_array(),
            "list_mcp_servers must answer with a servers array, got: {out}"
        );
    }

    // -- harness wiring (P0): client factory + is_configured follow the
    // provider file, so a provider saved after startup un-blocks /api/chat
    // without a restart -----------------------------------------------

    use crate::server::file_providers::FileProviderRegistry;

    type ClientFactory = Arc<
        dyn Fn() -> Result<
                crate::wiring::ActiveClient,
                crate::providers::ProviderError,
            > + Send
            + Sync,
    >;

    fn factory_for(reg: &Arc<FileProviderRegistry>) -> ClientFactory {
        let reg = reg.clone();
        Arc::new(move || client_from_active_config(&reg))
    }

    fn save_stub_provider(reg: &FileProviderRegistry) {
        reg.save_config(ProviderConfig {
            provider_id: "custom".to_string(),
            api_key: "k".to_string(),
            model: "stub-model".to_string(),
            base_url: Some("http://127.0.0.1:1/v1".to_string()),
            effort: None,
        })
        .expect("save_config must succeed");
    }

    #[test]
    fn client_factory_missing_config_is_unconfigured() {
        let dir = tempfile::tempdir().unwrap();
        let reg = Arc::new(FileProviderRegistry::with_base_dir(
            dir.path().to_path_buf(),
        ));
        let err = match client_from_active_config(&reg) {
            Ok(_) => panic!("factory must fail when no provider is configured"),
            Err(e) => e,
        };
        assert!(
            err.to_string().contains("cannot read providers.json"),
            "unexpected error: {err}"
        );
        assert!(active_model(&reg).is_none());
    }

    #[test]
    fn client_factory_builds_client_from_active_config() {
        let dir = tempfile::tempdir().unwrap();
        let reg = Arc::new(FileProviderRegistry::with_base_dir(
            dir.path().to_path_buf(),
        ));
        save_stub_provider(&reg);
        let active = client_from_active_config(&reg).expect("factory must build");
        assert_eq!(active.client.provider_id(), "custom");
        assert_eq!(active.client.default_model(), "stub-model");
        assert_eq!(active.provider_id, "custom");
        assert_eq!(active_model(&reg).as_deref(), Some("stub-model"));
    }

    #[test]
    fn wired_harness_is_configured_follows_provider_file() {
        let dir = tempfile::tempdir().unwrap();
        let reg = Arc::new(FileProviderRegistry::with_base_dir(
            dir.path().to_path_buf(),
        ));
        let harness = crate::wiring::WiredHarness::new(
            factory_for(&reg),
            String::new(),
            Arc::new(crate::tools::ToolRegistry::with_builtins()),
        );
        assert!(!harness.is_configured(), "no config → not configured");
        save_stub_provider(&reg);
        assert!(harness.is_configured(), "saved config → configured");
    }

    // -- skills dir resolution -------------------------------------------

    #[test]
    fn first_existing_dir_picks_first_match_in_order() {
        let base = tempfile::tempdir().unwrap();
        let missing = base.path().join("nope");
        let present = base.path().join("skills");
        std::fs::create_dir(&present).unwrap();
        // Missing candidates are skipped; the first existing one wins.
        assert_eq!(
            first_existing_dir(&[missing.clone(), present.clone()]),
            Some(present.clone())
        );
        // A file (not a dir) does not count.
        let file = base.path().join("file.txt");
        std::fs::write(&file, "x").unwrap();
        assert_eq!(first_existing_dir(&[file, present.clone()]), Some(present));
        // Nothing existing → None (honest empty, never invented).
        assert_eq!(first_existing_dir(&[missing]), None);
        assert_eq!(first_existing_dir(&[]), None);
    }

    #[test]
    fn default_skills_dir_only_returns_real_dirs() {
        // Whatever the environment, the resolver must never invent a path:
        // Some → is_dir, None → /api/skills answers the honest empty list.
        if let Some(dir) = default_skills_dir() {
            assert!(dir.is_dir(), "resolved skills dir must exist: {dir:?}");
        }
    }

    // -- group message turn trace (persist-design §1/§2, MemoryStorage
    // parity with the SQLite backend) ------------------------------------

    fn memory_group() -> (MemoryStorage, String, String) {
        let storage = MemoryStorage::new();
        let bot = storage
            .create_bot(NewBot {
                name: "EvalB".to_string(),
                description: String::new(),
                system_prompt: "You are EvalB.".to_string(),
                avatar_emoji: "🤖".to_string(),
                avatar_variant: None,
                avatar_color: None,
                allowed_tools: None,
                denied_tools: None,
                channel_bindings: None,
                skill_names: Vec::new(),
                provider_id: None,
                model: None,
                template_key: None,
            })
            .expect("create bot");
        let group = storage
            .create_bot_group("Team", vec![bot.id.clone()])
            .expect("create group");
        (storage, group.id, bot.id)
    }

    fn full_meta() -> GroupMessageMeta {
        GroupMessageMeta {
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
        }
    }

    #[test]
    fn memory_group_message_meta_round_trip_full() {
        let (storage, gid, bot_id) = memory_group();
        let meta = full_meta();
        let written = storage
            .add_bot_group_message(&gid, &bot_id, "EvalB", "Câu tổng hợp", &meta)
            .expect("add with meta");
        // The returned message carries the meta that was persisted.
        assert_eq!(written.meta(), meta);
        assert_eq!(written.plan.len(), 2);
        assert_eq!(written.plan[1].status, "in_progress");
        assert!(written.synthesis);

        // A handoff marker message carries only dm_id.
        let handoff_meta = GroupMessageMeta {
            dm_id: Some("bdm_1_2_3".to_string()),
            ..Default::default()
        };
        storage
            .add_bot_group_message(
                &gid,
                "__dm__",
                "🤖 Chief → EvalB",
                "[dm:bdm_1_2_3] 💬 Private DM (depth 1): việc riêng",
                &handoff_meta,
            )
            .expect("add handoff");

        let messages = storage.list_bot_group_messages(&gid);
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].meta(), meta);
        assert_eq!(messages[0].thought.as_deref(), Some("đuôi reasoning của lượt"));
        assert_eq!(
            messages[0].narration.as_deref(),
            Some("Đoạn mở đầu trước tool 1\n\nĐoạn trước tool 2")
        );
        assert_eq!(messages[1].meta(), handoff_meta);
        assert_eq!(messages[1].dm_id.as_deref(), Some("bdm_1_2_3"));
    }

    #[test]
    fn memory_group_message_without_meta_reads_back_empty_and_serializes_without_trace_fields() {
        let (storage, gid, _) = memory_group();
        storage
            .add_bot_group_message(&gid, "", "user", "hi team", &GroupMessageMeta::default())
            .expect("add plain");

        let messages = storage.list_bot_group_messages(&gid);
        assert_eq!(messages.len(), 1);
        let m = &messages[0];
        assert!(m.meta().is_empty(), "meta must be empty, got {:?}", m.meta());
        assert!(m.plan.is_empty());
        assert_eq!(m.thought, None);
        assert_eq!(m.narration, None);
        assert!(!m.synthesis);
        assert_eq!(m.dm_id, None);

        // §1.2: a trace-free message serializes byte-identically to the
        // pre-trace shape — none of the five fields may appear.
        let v: Value = serde_json::to_value(m).expect("serialize message");
        let obj = v.as_object().expect("message is an object");
        for field in ["plan", "thought", "narration", "synthesis", "dm_id"] {
            assert!(!obj.contains_key(field), "field {field} must be absent: {v}");
        }

        // And a message WITH a trace exposes all five flat fields.
        let (storage2, gid2, bot_id2) = memory_group();
        storage2
            .add_bot_group_message(&gid2, &bot_id2, "EvalB", "reply", &full_meta())
            .expect("add with meta");
        let m2 = storage2.list_bot_group_messages(&gid2).remove(0);
        let v2: Value = serde_json::to_value(&m2).expect("serialize traced message");
        assert_eq!(v2["plan"][0]["text"], serde_json::json!("Đọc file X"));
        assert_eq!(v2["plan"][0]["status"], serde_json::json!("done"));
        assert_eq!(v2["thought"], serde_json::json!("đuôi reasoning của lượt"));
        assert_eq!(v2["synthesis"], serde_json::json!(true));
    }

    #[test]
    fn memory_group_message_meta_is_normalized_at_the_write_boundary() {
        let (storage, gid, bot_id) = memory_group();
        // Empty/blank strings must persist as absent (§1.2) and an
        // out-of-enum plan status must coerce to `pending` — the same
        // normalization the SQLite write path applies.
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
        storage
            .add_bot_group_message(&gid, &bot_id, "EvalB", "reply", &meta)
            .expect("add");

        let messages = storage.list_bot_group_messages(&gid);
        assert_eq!(messages.len(), 1);
        let got = messages[0].meta();
        assert_eq!(got.thought, None);
        assert_eq!(got.narration, None);
        assert_eq!(got.dm_id, None);
        assert!(!got.synthesis);
        assert_eq!(got.plan.len(), 1);
        assert_eq!(got.plan[0].status, "pending");
    }

    // -- last_message preview parity (preview-design §2.3) ---------------

    #[test]
    fn memory_last_message_matches_sorted_last_and_empty_is_none() {
        let (storage, gid, bot_id) = memory_group();

        // Empty group: null on both the list and the get path.
        let created = storage.get_bot_group(&gid).expect("group exists");
        assert_eq!(created.last_message, None);
        let listed = storage.list_bot_groups();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].last_message, None);

        storage
            .add_bot_group_message(&gid, "", "user", "first", &GroupMessageMeta::default())
            .expect("add first");
        let last = storage
            .add_bot_group_message(&gid, &bot_id, "EvalB", "second reply", &GroupMessageMeta::default())
            .expect("add second");

        // Invariant: preview == sorted-last message ((created_at, id)).
        let mut sorted = storage.list_bot_group_messages(&gid);
        sorted.sort_by(|a, b| {
            a.created_at
                .cmp(&b.created_at)
                .then_with(|| a.id.cmp(&b.id))
        });
        assert_eq!(sorted.last().expect("has messages").id, last.id);

        let fetched = storage.get_bot_group(&gid).expect("group exists");
        let lm = fetched.last_message.as_ref().expect("preview");
        assert_eq!(lm.id, last.id);
        assert_eq!(lm.bot_id, bot_id);
        assert_eq!(lm.bot_name, "EvalB");
        assert_eq!(lm.text, "second reply");
        assert_eq!(lm.created_at, last.created_at);

        let listed = storage.list_bot_groups();
        assert_eq!(
            listed[0].last_message.as_ref().map(|m| &m.id),
            Some(&last.id)
        );

        // After a clear the preview returns to null.
        assert!(storage.clear_bot_group_messages(&gid));
        assert_eq!(storage.get_bot_group(&gid).expect("exists").last_message, None);
        assert_eq!(storage.list_bot_groups()[0].last_message, None);
    }

    #[test]
    fn memory_last_message_tie_uses_sort_order_not_insertion_order() {
        // Same trap as the SQLite audit (§3.3): two messages with the
        // same created_at, counter 2 inserted BEFORE counter 10.
        // Sorted by (created_at, id) the last is counter 2 ('1' < '2'
        // lexicographically), even though counter 10 was inserted last.
        // MemoryStorage must therefore take the max by (created_at, id),
        // not the vec's insertion `.last()`.
        let (storage, gid, _) = memory_group();
        let mk = |id: &str, text: &str| BotGroupMessage {
            id: id.to_string(),
            group_id: gid.clone(),
            bot_id: "bot-a".to_string(),
            bot_name: "A".to_string(),
            text: text.to_string(),
            created_at: 200,
            reactions: Vec::new(),
            plan: Vec::new(),
            thought: None,
            narration: None,
            synthesis: false,
            dm_id: None,
            reply_to_id: None,
        };
        {
            let mut inner = storage.inner.lock().expect("lock");
            let msgs = inner.bot_group_messages.entry(gid.clone()).or_default();
            msgs.push(mk("bmsg_100_1_2", "tie-counter-2"));
            msgs.push(mk("bmsg_100_1_10", "tie-counter-10-lex-smaller"));
        }
        let fetched = storage.get_bot_group(&gid).expect("group exists");
        let lm = fetched.last_message.as_ref().expect("preview");
        assert_eq!(lm.id, "bmsg_100_1_2");
        assert_eq!(lm.text, "tie-counter-2");
        let listed = storage.list_bot_groups();
        assert_eq!(
            listed[0].last_message.as_ref().map(|m| m.id.as_str()),
            Some("bmsg_100_1_2")
        );
    }
}
