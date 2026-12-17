//! Real channel connections: Telegram, Discord and Messenger against
//! their live platform APIs.
//!
//! Port of Python's `gateway/channels/telegram.py` reply path with the
//! registry mechanics of `gateway/channel.py`, extended to Discord
//! (`GET /users/@me` verify, channel message send, message polling) and
//! Messenger (Graph API Page-token verify + send).
//!
//! Credentials live in `$DIAS_HOME/channels/<id>.json` (default
//! `~/.dias/channels/<id>.json`, mode 0600), written atomically, one file
//! per channel:
//!
//! ```json
//! {"token": "...", "bot_username": "mybot", "connected_at": "2026-10-17T10:00:00"}
//! ```
//!
//! The pre-0.6 single-file layout (`$DIAS_HOME/channels.json`) is still
//! read as a fallback and migrated on the next connect/disconnect.
//!
//! The token is never echoed into responses, logs, or error messages.
//! Tests never touch the real platform APIs: every API base is injectable
//! and unit tests drive a local mock HTTP server.

pub mod adapter;
pub mod discord;
pub mod discord_gateway;
pub mod feishu;
pub mod line;
pub mod messenger;
pub mod model;
pub mod slack;
pub mod slack_socket;
pub mod telegram;
pub mod whatsapp;
pub mod zalo;

#[cfg(test)]
mod mock;

use std::{collections::HashMap, fs, path::PathBuf, sync::Mutex};

use serde::{Deserialize, Serialize};

use serde_json::Value;

use super::state::*;

/// Display name per channel id.
fn display_name(id: &str) -> &'static str {
    match id {
        "telegram" => "Telegram",
        "discord" => "Discord",
        "slack" => "Slack",
        "whatsapp" => "WhatsApp",
        "line" => "Line",
        "feishu" => "Feishu",
        "zalo" => "Zalo",
        "messenger" => "Messenger",
        "zalo-personal" => "Zalo Personal",
        "whatsapp-personal" => "WhatsApp Personal",
        "facebook-personal" => "Facebook Personal",
        _ => "Unknown",
    }
}

/// Bridge-personal channels (BBP): external-bridge channels that are
/// NOT legacy registry channels (no token connect flow), but whose
/// stored config files the registry still manages — binding writes
/// and the P2 risk-ack store accept these ids additively.
pub(crate) const BRIDGE_PERSONAL_CHANNELS: &[&str] =
    &["zalo-personal", "whatsapp-personal", "facebook-personal"];

/// Channels with a real platform implementation (verify + send;
/// Telegram and Discord also poll for ingress; Messenger/WhatsApp/LINE/
/// Zalo receive via webhooks).
const REAL_CHANNELS: &[&str] = &[
    "telegram",
    "discord",
    "messenger",
    "slack",
    "whatsapp",
    "line",
    "zalo",
    "feishu",
];

/// One channel's stored credential. `pub(crate)` (widened from
/// private with BBP v2) so the adapter layer can name the type the
/// shared loader returns; it is still never exposed outside the
/// crate or returned by any API.
#[derive(Clone, Default, Serialize, Deserialize)]
pub(crate) struct StoredChannel {
    #[serde(default)]
    token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    bot_username: Option<String>,
    #[serde(default)]
    connected_at: String,
    /// Bot bound to this channel for auto-replies (owner opt-in;
    /// edited via `POST /api/channels/{id}/binding` / the settings
    /// UI). Only meaningful together with `auto_reply`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    bot_id: Option<String>,
    /// Auto-reply runner opt-in: when true (and `bot_id` names a bot),
    /// the channel runner polls this channel and answers inbound
    /// messages as that bot. Absent/false = the pre-runner behavior.
    #[serde(default, skip_serializing_if = "is_false")]
    auto_reply: bool,
    /// Discord channel ids the auto-reply runner polls for inbound
    /// messages, e.g. `"poll_channel_ids": ["123456789", "987654321"]`.
    /// Discord has no "all channels" ingress (no gateway in v1), so
    /// the owner lists the text channels to watch explicitly. Only
    /// meaningful for `discord` together with `auto_reply`; the runner
    /// keeps a persisted per-channel cursor (kv
    /// `channels.runner_cursor.discord.<channel_id>`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    poll_channel_ids: Vec<String>,
    /// BBP v2 (design §10.4): which account of this channel the file
    /// holds. `None` = the `"default"` account (every pre-BBP file).
    /// Additive serde only: old files deserialize with `None`, and
    /// the field is omitted on write while unset, so legacy files
    /// round-trip byte-identically in shape.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    account_id: Option<String>,
    /// BBP v2 (design §10.3/§10.4): per-channel secret storage
    /// (webhook app secrets and friends), keyed by secret name.
    /// STORAGE ONLY in P0 (Amendment A §3): no webhook receiver
    /// changes its enforcement because a secret exists here.
    /// Never printed (see the `Debug` impl) and never returned by
    /// any API.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    secrets: HashMap<String, String>,
    /// BBP P2 risk gate: the owner has acknowledged the risks of
    /// this (unofficial, personal-account) channel. Additive serde
    /// exactly like `auto_reply`: absent/false is omitted on write,
    /// so legacy files round-trip byte-identically in shape. Only
    /// `whatsapp-personal` consumes the flag in v1 (supervisor
    /// registration gate + `account.ack_risk` conveyance); it is
    /// stored generically for any channel.
    #[serde(default, skip_serializing_if = "is_false")]
    risk_acknowledged: bool,
    /// When the risk acknowledgement was recorded (ISO timestamp).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    risk_acknowledged_at: Option<String>,
    /// Per-binding sender allowlist for admission at intake
    /// (IDEA 2): who may trigger the bound bot through THIS channel
    /// binding. Additive serde exactly like the risk-ack fields:
    /// absent/empty is omitted on write, so legacy files round-trip
    /// byte-identically in shape. Empty = NOT enforced.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    sender_allowlist: Vec<crate::server::admission::AllowedSender>,
}

fn is_false(b: &bool) -> bool {
    !*b
}

impl StoredChannel {
    /// The effective account id: the stored one, or `"default"`
    /// for legacy files that predate the field (§10.4).
    pub(crate) fn account_id_or_default(&self) -> &str {
        self.account_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("default")
    }

    /// One stored secret by key (BBP v2 storage, §10.3). The value
    /// is a credential: callers must never log or return it.
    pub(crate) fn secret(&self, key: &str) -> Option<&str> {
        self.secrets.get(key).map(String::as_str)
    }
}

impl std::fmt::Debug for StoredChannel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoredChannel")
            .field("token", &"<redacted>")
            .field("bot_username", &self.bot_username)
            .field("connected_at", &self.connected_at)
            .field("bot_id", &self.bot_id)
            .field("auto_reply", &self.auto_reply)
            .field("poll_channel_ids", &self.poll_channel_ids)
            .field("account_id", &self.account_id)
            // Redaction fix (BBP v2): secret VALUES must never
            // print — the map prints as a placeholder, like `token`.
            .field("secrets", &"<redacted>")
            .field("risk_acknowledged", &self.risk_acknowledged)
            .field("risk_acknowledged_at", &self.risk_acknowledged_at)
            .field("sender_allowlist", &self.sender_allowlist)
            .finish()
    }
}

/// Legacy `$DIAS_HOME/channels.json` document (pre-0.6 single file).
#[derive(Debug, Default, Serialize, Deserialize)]
struct LegacyChannelsFile {
    #[serde(default)]
    channels: HashMap<String, StoredChannel>,
}

/// Load one channel's stored credential from a Dias home directory:
/// the per-channel file (`<base_dir>/channels/<id>.json`) first, then
/// the legacy single-file layout (`<base_dir>/channels.json`). This
/// is exactly [`FileChannelRegistry`]'s resolution (its `load_channel`
/// delegates here) exposed `pub(crate)` so the BBP adapter layer
/// (`adapter::TelegramAdapter`) reads the SAME `StoredChannel` file
/// the legacy registry reads — at call time, never cached — without
/// constructing a whole registry. Returns `None` when no file holds
/// a non-empty token for `id`.
pub(crate) fn load_stored_channel_from(base_dir: &std::path::Path, id: &str) -> Option<StoredChannel> {
    if let Some(filename) = safe_filename(id) {
        let path = base_dir.join("channels").join(filename);
        if let Ok(raw) = fs::read_to_string(&path) {
            if let Ok(stored) = serde_json::from_str::<StoredChannel>(&raw) {
                if !stored.token.trim().is_empty() {
                    return Some(stored);
                }
            }
        }
    }
    // Legacy fallback.
    if let Ok(raw) = fs::read_to_string(base_dir.join("channels.json")) {
        if let Ok(doc) = serde_json::from_str::<LegacyChannelsFile>(&raw) {
            if let Some(stored) = doc.channels.get(id) {
                if !stored.token.trim().is_empty() {
                    return Some(stored.clone());
                }
            }
        }
    }
    None
}

/// Load one channel's stored config WITHOUT the non-empty-token
/// requirement of [`load_stored_channel_from`] (BBP P2): the
/// risk-ack store must see config files that exist before any
/// credential does (e.g. the file the risk-ack route creates for
/// `whatsapp-personal` ahead of QR login). Same resolution order:
/// per-channel file first, then the legacy single-file layout.
/// Returns `None` when no file holds an entry for `id` at all.
pub(crate) fn load_stored_channel_raw_from(
    base_dir: &std::path::Path,
    id: &str,
) -> Option<StoredChannel> {
    if let Some(filename) = safe_filename(id) {
        let path = base_dir.join("channels").join(filename);
        if let Ok(raw) = fs::read_to_string(&path) {
            if let Ok(stored) = serde_json::from_str::<StoredChannel>(&raw) {
                return Some(stored);
            }
        }
    }
    if let Ok(raw) = fs::read_to_string(base_dir.join("channels.json")) {
        if let Ok(doc) = serde_json::from_str::<LegacyChannelsFile>(&raw) {
            if let Some(stored) = doc.channels.get(id) {
                return Some(stored.clone());
            }
        }
    }
    None
}

/// Whether any stored config entry exists for `id` (token or not) —
/// see [`load_stored_channel_raw_from`].
pub(crate) fn stored_channel_file_exists_from(base_dir: &std::path::Path, id: &str) -> bool {
    load_stored_channel_raw_from(base_dir, id).is_some()
}

/// Whether the stored config for `id` carries an in-effect risk
/// acknowledgement (BBP P2), resolved with the raw (token-agnostic)
/// loader so a pre-login config file counts.
pub(crate) fn risk_acknowledged_from(base_dir: &std::path::Path, id: &str) -> bool {
    load_stored_channel_raw_from(base_dir, id)
        .map(|s| s.risk_acknowledged)
        .unwrap_or(false)
}

/// Keep filenames safe: only alphanumerics, dash, underscore.
fn safe_filename(id: &str) -> Option<String> {
    if id.is_empty()
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return None;
    }
    Some(format!("{id}.json"))
}

// ---------------------------------------------------------------------------
// File-backed registry
// ---------------------------------------------------------------------------

/// Channel registry persisted to `$DIAS_HOME/channels/<id>.json` (0600).
///
/// Construct with [`FileChannelRegistry::new`] (honours `DIAS_HOME`, like
/// Python) or [`FileChannelRegistry::with_base_dir`] for tests.
pub struct FileChannelRegistry {
    base_dir: PathBuf,
    channels_dir: PathBuf,
    legacy_path: PathBuf,
    telegram_api: String,
    discord_api: String,
    messenger_api: String,
    slack_api: String,
    whatsapp_api: String,
    line_api: String,
    zalo_api: String,
    feishu_api: String,
    /// In-memory lock so concurrent connect/disconnect calls serialize
    /// their read-modify-write cycles.
    write_lock: Mutex<()>,
    /// Single-use OAuth CSRF states → creation time (Messenger login).
    /// Entries expire after [`OAUTH_STATE_TTL_SECS`].
    oauth_states: Mutex<HashMap<String, std::time::Instant>>,
    /// Webhook ingress queue: channel id → pending inbound messages.
    /// Webhook routes push here; `poll_updates` drains per channel.
    webhook_queue: Mutex<HashMap<String, Vec<InboundMessage>>>,
    /// Verify secrets for inbound webhooks (Messenger/WhatsApp `hub.verify_token`).
    webhook_verify_tokens: Mutex<HashMap<String, String>>,
}

/// How long a minted OAuth `state` stays valid (seconds).
const OAUTH_STATE_TTL_SECS: u64 = 600;

/// Filename (inside `$DIAS_HOME/channels/`) holding the Facebook App
/// credentials for the Messenger OAuth login flow.
const OAUTH_CONFIG_FILENAME: &str = "messenger_oauth.json";

/// Mint an unpredictable CSRF state token: 256 bits from the OS CSPRNG
/// (`getrandom`), lowercase hex (64 chars).
///
/// The old implementation hashed `(wall-clock nanos, pid, counter)` with
/// `DefaultHasher` (SipHash with a fixed, process-wide key) — predictable
/// to anyone who can guess the mint time, defeating the CSRF protection.
/// Never fall back to a predictable source: a CSPRNG failure is a hard
/// error, not a degraded state.
fn mint_oauth_state() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    getrandom::getrandom(&mut bytes)
        .map_err(|e| format!("CSPRNG failure while minting Messenger OAuth state: {e}"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// The Telegram Bot API base for production constructions:
/// `DIAS_TELEGRAM_API_BASE` when set (self-hosted Bot API servers —
/// a real Telegram deployment option — and local capture rigs),
/// otherwise the canonical `https://api.telegram.org`. Test
/// constructors keep taking explicit bases and never read the env.
pub fn telegram_api_base() -> String {
    match std::env::var("DIAS_TELEGRAM_API_BASE") {
        Ok(v) if !v.trim().is_empty() => v.trim().trim_end_matches('/').to_string(),
        _ => telegram::API_BASE.to_string(),
    }
}

impl FileChannelRegistry {
    /// Production constructor: `$DIAS_HOME/channels/`, real platform APIs.
    pub fn new() -> Self {
        Self::with_base_dir_and_apis(
            dias_home_dir(),
            telegram_api_base(),
            discord::API_BASE.to_string(),
            messenger::API_BASE.to_string(),
            slack::API_BASE.to_string(),
            whatsapp::API_BASE.to_string(),
            line::API_BASE.to_string(),
            zalo::API_BASE.to_string(),
        )
    }

    /// Constructor with an explicit base directory (tests).
    pub fn with_base_dir(base_dir: PathBuf) -> Self {
        Self::with_base_dir_and_apis(
            base_dir,
            telegram::API_BASE.to_string(),
            discord::API_BASE.to_string(),
            messenger::API_BASE.to_string(),
            slack::API_BASE.to_string(),
            whatsapp::API_BASE.to_string(),
            line::API_BASE.to_string(),
            zalo::API_BASE.to_string(),
        )
    }

    /// Constructor with an explicit base directory and Telegram API base
    /// (kept for compatibility; other platforms use their real bases).
    /// Tests driving all platforms through one mock server can use
    /// [`FileChannelRegistry::with_base_dir_and_apis`].
    pub fn with_base_dir_and_api(base_dir: PathBuf, telegram_api: String) -> Self {
        Self::with_base_dir_and_apis(
            base_dir,
            telegram_api,
            discord::API_BASE.to_string(),
            messenger::API_BASE.to_string(),
            slack::API_BASE.to_string(),
            whatsapp::API_BASE.to_string(),
            line::API_BASE.to_string(),
            zalo::API_BASE.to_string(),
        )
    }

    /// Constructor with an explicit base directory and per-platform API
    /// bases (tests drive local mock servers through this).
    #[allow(clippy::too_many_arguments)]
    pub fn with_base_dir_and_apis(
        base_dir: PathBuf,
        telegram_api: String,
        discord_api: String,
        messenger_api: String,
        slack_api: String,
        whatsapp_api: String,
        line_api: String,
        zalo_api: String,
    ) -> Self {
        let channels_dir = base_dir.join("channels");
        let legacy_path = base_dir.join("channels.json");
        Self {
            base_dir,
            channels_dir,
            legacy_path,
            telegram_api,
            discord_api,
            messenger_api,
            slack_api,
            whatsapp_api,
            line_api,
            zalo_api,
            // Feishu defaults to the real platform base here; the
            // pre-existing constructor signatures stay untouched
            // (Amendment A) — tests override via `with_feishu_api`,
            // and pointing the base at open.larksuite.com switches
            // the channel to Lark (international).
            feishu_api: feishu::API_BASE.to_string(),
            write_lock: Mutex::new(()),
            oauth_states: Mutex::new(HashMap::new()),
            webhook_queue: Mutex::new(HashMap::new()),
            webhook_verify_tokens: Mutex::new(HashMap::new()),
        }
    }

    /// The legacy config file path (useful for tests / diagnostics).
    pub fn path(&self) -> &PathBuf {
        &self.legacy_path
    }

    /// Override the Feishu API base (tests drive a mock server
    /// through this; production can point it at
    /// `https://open.larksuite.com` for Lark). Builder-style so the
    /// existing constructor signatures stay unchanged.
    pub fn with_feishu_api(mut self, feishu_api: String) -> Self {
        self.feishu_api = feishu_api;
        self
    }

    /// Per-channel config file path.
    fn channel_path(&self, id: &str) -> Option<PathBuf> {
        safe_filename(id).map(|f| self.channels_dir.join(f))
    }

    /// Load one channel's credential: per-channel file first, then the
    /// legacy single-file layout.
    fn load_channel(&self, id: &str) -> Option<StoredChannel> {
        // Pure delegation to the free helper below (same paths, same
        // semantics) so BBP adapters resolve credentials identically.
        load_stored_channel_from(&self.base_dir, id)
    }

    /// Atomic 0600 write of one channel's file; also scrubs the id from
    /// the legacy file so the migration is one-way.
    fn save_channel(&self, id: &str, stored: &StoredChannel) -> Result<(), String> {
        let filename = safe_filename(id)
            .ok_or_else(|| format!("invalid channel id: {id}"))?;
        let text = serde_json::to_string_pretty(stored)
            .map_err(|e| format!("failed to serialize channel config: {e}"))?;
        atomic_write_secret(&self.channels_dir, &filename, &text)
            .map_err(|e| format!("failed to save channel config: {e}"))?;
        self.scrub_legacy(id);
        Ok(())
    }

    /// Remove one channel's file (missing file is fine); also scrubs the
    /// legacy file. Returns true if anything was removed.
    fn remove_channel(&self, id: &str) -> bool {
        let mut removed = false;
        if let Some(path) = self.channel_path(id) {
            if fs::remove_file(&path).is_ok() {
                removed = true;
            }
        }
        if self.scrub_legacy(id) {
            removed = true;
        }
        removed
    }

    /// Delete `id` from the legacy single-file layout. Returns true when
    /// an entry was actually removed (and the file rewritten).
    fn scrub_legacy(&self, id: &str) -> bool {
        let raw = match fs::read_to_string(&self.legacy_path) {
            Ok(r) => r,
            Err(_) => return false,
        };
        let mut doc: LegacyChannelsFile = match serde_json::from_str(&raw) {
            Ok(d) => d,
            Err(_) => return false,
        };
        if doc.channels.remove(id).is_none() {
            return false;
        }
        let text = match serde_json::to_string_pretty(&doc) {
            Ok(t) => t,
            Err(_) => return false,
        };
        atomic_write_secret(&self.base_dir, "channels.json", &text).is_ok()
    }

    fn is_supported(id: &str) -> bool {
        REAL_CHANNELS.contains(&id)
    }

    fn unsupported_info(id: &str) -> ChannelInfo {
        let known = KNOWN_CHANNELS.contains(&id);
        ChannelInfo {
            id: id.to_string(),
            name: display_name(id).to_string(),
            status: "unsupported".to_string(),
            supported: false,
            detail: Some(if known {
                format!("{} chưa hỗ trợ trong bản này", display_name(id))
            } else {
                "unknown channel".to_string()
            }),
        }
    }

    fn stored_token(&self, id: &str) -> Result<StoredChannel, ChannelError> {
        match self.load_channel(id) {
            Some(s) => Ok(s),
            None => Err(ChannelError::bad_request(format!(
                "{} chưa được kết nối — hãy connect trước",
                display_name(id)
            ))),
        }
    }

    // ------------------------------------------------------------------
    // Messenger Facebook OAuth login flow
    // ------------------------------------------------------------------

    /// Path of the OAuth app-credentials file.
    fn oauth_config_path(&self) -> PathBuf {
        self.channels_dir.join(OAUTH_CONFIG_FILENAME)
    }

    /// Load the saved Facebook App credentials, if any.
    fn load_oauth_config(&self) -> Option<MessengerOAuthConfig> {
        let raw = fs::read_to_string(self.oauth_config_path()).ok()?;
        let cfg: MessengerOAuthConfig = serde_json::from_str(&raw).ok()?;
        if cfg.app_id.trim().is_empty() || cfg.app_secret.is_empty() {
            return None;
        }
        Some(cfg)
    }

    /// Persist Facebook App credentials (0600, atomic). The secret is
    /// never echoed back to callers.
    fn save_oauth_config(&self, app_id: &str, app_secret: &str) -> Result<(), String> {
        let app_id = app_id.trim();
        if app_id.is_empty() {
            return Err("Facebook App ID is required".to_string());
        }
        if app_secret.is_empty() {
            return Err("Facebook App Secret is required".to_string());
        }
        let cfg = MessengerOAuthConfig {
            app_id: app_id.to_string(),
            app_secret: app_secret.to_string(),
        };
        let text = serde_json::to_string_pretty(&cfg)
            .map_err(|e| format!("failed to serialize oauth config: {e}"))?;
        atomic_write_secret(&self.channels_dir, OAUTH_CONFIG_FILENAME, &text)
            .map_err(|e| format!("failed to save oauth config: {e}"))?;
        Ok(())
    }

    /// Mint a single-use CSRF state and build the Facebook Login URL.
    /// `redirect_uri` is the backend's own callback URL (derived from the
    /// request Host so it always matches this server's address).
    fn oauth_start(&self, redirect_uri: &str) -> Result<String, ChannelError> {
        let cfg = self.load_oauth_config().ok_or_else(|| {
            ChannelError::bad_request(
                "Facebook App chưa được cấu hình — nhập App ID và App Secret trước",
            )
        })?;
        let state =
            mint_oauth_state().map_err(|e| ChannelError::new(500, e))?;
        // Prune expired states, then store the fresh one.
        if let Ok(mut states) = self.oauth_states.lock() {
            let now = std::time::Instant::now();
            states.retain(|_, t| now.duration_since(*t).as_secs() < OAUTH_STATE_TTL_SECS);
            states.insert(state.clone(), now);
        }
        Ok(messenger::authorize_url(&cfg.app_id, redirect_uri, &state))
    }

    /// Validate the single-use `state`, exchange `code` for a user token,
    /// take the first managed Page and persist its Page token as the
    /// messenger credential (verified first, like a manual connect).
    /// `Ok` → the connected Page's display name.
    async fn oauth_callback(
        &self,
        code: &str,
        state: &str,
        redirect_uri: &str,
    ) -> Result<String, ChannelError> {
        // Single-use state check first: unknown/expired/replayed → 400.
        let fresh = self
            .oauth_states
            .lock()
            .map(|mut states| {
                let valid = states
                    .remove(state)
                    .map(|t| std::time::Instant::now().duration_since(t).as_secs() < OAUTH_STATE_TTL_SECS)
                    .unwrap_or(false);
                // Opportunistic prune on every callback.
                let now = std::time::Instant::now();
                states.retain(|_, t| now.duration_since(*t).as_secs() < OAUTH_STATE_TTL_SECS);
                valid
            })
            .unwrap_or(false);
        if !fresh {
            return Err(ChannelError::bad_request(
                "OAuth state không hợp lệ hoặc đã hết hạn — hãy bấm Connect lại",
            ));
        }
        let cfg = self.load_oauth_config().ok_or_else(|| {
            ChannelError::new(500, "Facebook App config biến mất giữa chừng — hãy cấu hình lại")
        })?;
        let messenger_api = self.messenger_api.clone();
        let msg_cfg = messenger::OAuthConfig {
            app_id: cfg.app_id.clone(),
            app_secret: cfg.app_secret.clone(),
        };
        let user_token = messenger::exchange_code(&messenger_api, &msg_cfg, redirect_uri, code)
            .await
            .map_err(ChannelError::upstream)?;
        let pages = messenger::list_pages(&messenger_api, &user_token)
            .await
            .map_err(ChannelError::upstream)?;
        // Never keep the short-lived user token: only the Page token is stored.
        drop(user_token);
        let page = pages.into_iter().next().ok_or_else(|| {
            ChannelError::upstream(
                "Tài khoản Facebook này không quản lý Page nào — hãy tạo Page rồi thử lại",
            )
        })?;
        let page_name = if page.name.is_empty() {
            page.id.clone()
        } else {
            page.name.clone()
        };
        // `connect` re-verifies the Page token live before persisting it.
        self.connect("messenger", &page.access_token).await?;
        Ok(page_name)
    }

    // ------------------------------------------------------------------
    // Feishu connect (multi-value credential)
    // ------------------------------------------------------------------

    /// Verify the Feishu credential pair LIVE (tenant token + bot
    /// info) and only then persist it: `token` := the App Secret,
    /// `bot_username` := the bot's app name, and the App ID /
    /// Verification Token / Encrypt Key in `secrets` under
    /// `app_id` / `verification_token` / `encrypt_key`. A rejected
    /// credential is never saved. `None` webhook secrets preserve
    /// whatever is already stored (a reconnect must not silently
    /// drop them); `Some("")` clears the encrypt key.
    pub(crate) async fn verify_and_persist_feishu(
        &self,
        app_id: &str,
        app_secret: &str,
        verification_token: Option<&str>,
        encrypt_key: Option<&str>,
    ) -> Result<ChannelConnectInfo, ChannelError> {
        let app_id = app_id.trim();
        if app_id.is_empty() {
            return Err(ChannelError::bad_request("Feishu App ID is required"));
        }
        if app_secret.is_empty() {
            return Err(ChannelError::bad_request(
                "Feishu App Secret is required",
            ));
        }
        // Live verification BEFORE persisting — a bad secret is
        // never saved. Error messages never contain the secret.
        let identity = feishu::verify_credentials(&self.feishu_api, app_id, app_secret)
            .await
            .map_err(ChannelError::upstream)?;
        let username = if identity.app_name.is_empty() {
            identity.open_id.clone()
        } else {
            identity.app_name.clone()
        };
        let _guard = self
            .write_lock
            .lock()
            .map_err(|_| ChannelError::new(500, "failed to save channel config"))?;
        // Raw load: a staged unified-login config (App ID secret,
        // no token yet) must carry its binding/secrets over too.
        let existing = load_stored_channel_raw_from(&self.base_dir, "feishu");
        let mut secrets = existing
            .as_ref()
            .map(|s| s.secrets.clone())
            .unwrap_or_default();
        secrets.insert("app_id".to_string(), app_id.to_string());
        if let Some(vt) = verification_token {
            let vt = vt.trim();
            if !vt.is_empty() {
                secrets.insert("verification_token".to_string(), vt.to_string());
            }
        }
        match encrypt_key {
            Some(ek) if !ek.trim().is_empty() => {
                secrets.insert("encrypt_key".to_string(), ek.trim().to_string());
            }
            Some(_) => {
                secrets.remove("encrypt_key");
            }
            None => {}
        }
        self.save_channel(
            "feishu",
            &StoredChannel {
                token: app_secret.to_string(),
                bot_username: Some(username.clone()),
                connected_at: now_iso(),
                bot_id: existing.as_ref().and_then(|s| s.bot_id.clone()),
                auto_reply: existing.as_ref().map(|s| s.auto_reply).unwrap_or(false),
                poll_channel_ids: existing
                    .as_ref()
                    .map(|s| s.poll_channel_ids.clone())
                    .unwrap_or_default(),
                account_id: existing.as_ref().and_then(|s| s.account_id.clone()),
                secrets,
                risk_acknowledged: existing
                    .as_ref()
                    .map(|s| s.risk_acknowledged)
                    .unwrap_or(false),
                risk_acknowledged_at: existing
                    .as_ref()
                    .and_then(|s| s.risk_acknowledged_at.clone()),
                sender_allowlist: existing
                    .as_ref()
                    .map(|s| s.sender_allowlist.clone())
                    .unwrap_or_default(),
            },
        )
        .map_err(|e| ChannelError::new(500, e))?;
        Ok(ChannelConnectInfo {
            message: format!("Đã kết nối Feishu bot \"{username}\""),
            bot_username: Some(username),
        })
    }

    /// Stage a Feishu App ID into the stored config's secrets
    /// WITHOUT connecting (unified-login partial state — the
    /// renderer submits one field at a time). The staged config
    /// carries no token, so `info` keeps reporting `not-configured`
    /// and nothing can send until the App Secret step verifies the
    /// pair via [`Self::verify_and_persist_feishu`]. A config file
    /// we cannot parse is refused, never overwritten.
    pub(crate) fn stage_feishu_app_id(&self, app_id: &str) -> Result<(), ChannelError> {
        let app_id = app_id.trim();
        if app_id.is_empty() {
            return Err(ChannelError::bad_request("Feishu App ID is required"));
        }
        let _guard = self
            .write_lock
            .lock()
            .map_err(|_| ChannelError::new(500, "failed to save channel config"))?;
        if load_stored_channel_raw_from(&self.base_dir, "feishu").is_none()
            && self.channel_path("feishu").map(|p| p.exists()).unwrap_or(false)
        {
            return Err(ChannelError::new(
                500,
                "channel config is not valid JSON — refusing to overwrite it",
            ));
        }
        let mut stored =
            load_stored_channel_raw_from(&self.base_dir, "feishu").unwrap_or_default();
        stored
            .secrets
            .insert("app_id".to_string(), app_id.to_string());
        self.save_channel("feishu", &stored)
            .map_err(|e| ChannelError::new(500, e))
    }

    /// Drain (take + clear) the webhook queue for one channel.
    /// Inherent method so both the trait impl and tests can use it.
    pub(crate) fn drain_webhook_queue(&self, id: &str) -> Vec<InboundMessage> {
        self.webhook_queue
            .lock()
            .map(|mut q| q.remove(id).unwrap_or_default())
            .unwrap_or_default()
    }
}

impl Default for FileChannelRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl ChannelRegistry for FileChannelRegistry {
    fn channel_ids(&self) -> Vec<String> {
        KNOWN_CHANNELS.iter().map(|s| s.to_string()).collect()
    }

    fn info(&self, id: &str) -> ChannelInfo {
        if !Self::is_supported(id) {
            return Self::unsupported_info(id);
        }
        match self.load_channel(id) {
            Some(stored) => ChannelInfo {
                id: id.to_string(),
                name: display_name(id).to_string(),
                status: "connected".to_string(),
                supported: true,
                detail: {
                    let base = stored
                        .bot_username
                        .as_deref()
                        .map(|u| format!("@{u}"));
                    // Feishu disclosure: a channel can be connected
                    // (credentials verified) with NO Verification
                    // Token stored — legacy composite connect, or the
                    // unified flow before its token step. Its webhook
                    // is fail-closed, so inbound is silently dead
                    // while the row says "connected"; the detail must
                    // say so instead of implying all is well.
                    if id == "feishu"
                        && !stored
                            .secret("verification_token")
                            .is_some_and(|t| !t.trim().is_empty())
                    {
                        Some(match base {
                            Some(b) => {
                                format!("{b} — add the Verification Token to receive messages")
                            }
                            None => {
                                "add the Verification Token to receive messages".to_string()
                            }
                        })
                    } else {
                        base
                    }
                },
            },
            None => ChannelInfo {
                id: id.to_string(),
                name: display_name(id).to_string(),
                status: "not-configured".to_string(),
                supported: true,
                detail: Some(match id {
                    "telegram" => "Chưa cấu hình — dán bot token để kết nối".to_string(),
                    "discord" => "Chưa cấu hình — dán Discord bot token để kết nối".to_string(),
                    "messenger" => {
                        "Chưa cấu hình — dán Facebook Page access token để kết nối".to_string()
                    }
                    "slack" => "Chưa cấu hình — dán Slack Bot token (xoxb-...) để kết nối".to_string(),
                    "whatsapp" => {
                        "Chưa cấu hình — nhập <access_token>:<phone_number_id> để kết nối".to_string()
                    }
                    "line" => "Chưa cấu hình — dán LINE Channel access token để kết nối".to_string(),
                    "zalo" => "Chưa cấu hình — dán Zalo OA access token để kết nối".to_string(),
                    "feishu" => "Chưa cấu hình — nhập <app_id>:<app_secret> của Feishu app để kết nối (webhook cần thêm Verification Token qua luồng đăng nhập thống nhất)".to_string(),
                    _ => "Chưa cấu hình".to_string(),
                }),
            },
        }
    }

    fn connect(
        &self,
        id: &str,
        token: &str,
    ) -> BoxFuture<'_, Result<ChannelConnectInfo, ChannelError>> {
        let id = id.to_string();
        let token = token.trim().to_string();
        let (telegram_api, discord_api, messenger_api, slack_api, whatsapp_api, line_api, zalo_api) = (
            self.telegram_api.clone(),
            self.discord_api.clone(),
            self.messenger_api.clone(),
            self.slack_api.clone(),
            self.whatsapp_api.clone(),
            self.line_api.clone(),
            self.zalo_api.clone(),
        );
        Box::pin(async move {
            if !KNOWN_CHANNELS.contains(&id.as_str()) {
                return Err(ChannelError::not_found(format!("unknown channel: {id}")));
            }
            if !Self::is_supported(&id) {
                return Err(ChannelError::bad_request(format!(
                    "{} chưa hỗ trợ trong bản này",
                    display_name(&id)
                )));
            }
            if token.is_empty() {
                return Err(ChannelError::bad_request("token is required"));
            }
            // Feishu takes a credential PAIR, not a single token:
            // the legacy single-token grammar is the composite
            // `<app_id>:<app_secret>` (split on the FIRST ':'), and
            // the pair goes through the same verify-then-persist as
            // `connect_feishu`, with no webhook secrets (the
            // Verification Token must be added via the unified login
            // flow — the webhook is fail-closed without it).
            if id.as_str() == "feishu" {
                let (app_id, app_secret) = match token.split_once(':') {
                    Some((a, s)) if !a.trim().is_empty() && !s.trim().is_empty() => {
                        (a.trim(), s.trim())
                    }
                    _ => {
                        return Err(ChannelError::bad_request(
                            "Feishu credential format: <app_id>:<app_secret> — nhập App ID rồi dấu : rồi App Secret",
                        ));
                    }
                };
                return self
                    .verify_and_persist_feishu(app_id, app_secret, None, None)
                    .await;
            }
            // Live verification BEFORE persisting: a bad credential is
            // never saved. Error messages never contain the token.
            let (username, message) = match id.as_str() {
                "telegram" => {
                    if !telegram::valid_bot_token_format(&token) {
                        // Cheap pre-check so an obviously-wrong paste fails
                        // fast; the live getMe call is the real validation.
                        return Err(ChannelError::bad_request(
                            "invalid bot token format (expected <digits>:<secret>)",
                        ));
                    }
                    let identity = telegram::verify_token(&telegram_api, &token)
                        .await
                        .map_err(ChannelError::upstream)?;
                    let username = identity.username.clone();
                    let message = match &username {
                        Some(u) => format!("Đã kết nối Telegram bot @{u}"),
                        None => "Đã kết nối Telegram bot".to_string(),
                    };
                    (username, message)
                }
                "discord" => {
                    // Discord bot tokens have no stable public format —
                    // the live /users/@me call is the validation.
                    let identity = discord::verify_token(&discord_api, &token)
                        .await
                        .map_err(ChannelError::upstream)?;
                    let username = Some(identity.username.clone());
                    let message = match &identity.display_name {
                        Some(d) => format!("Đã kết nối Discord bot {d} (@{})", identity.username),
                        None => format!("Đã kết nối Discord bot @{}", identity.username),
                    };
                    (username, message)
                }
                "messenger" => {
                    let page = messenger::verify_token(&messenger_api, &token)
                        .await
                        .map_err(ChannelError::upstream)?;
                    let message = if page.name.is_empty() {
                        "Đã kết nối Messenger Page".to_string()
                    } else {
                        format!("Đã kết nối Messenger Page \"{}\"", page.name)
                    };
                    (Some(page.name.clone()), message)
                }
                "slack" => {
                    let identity = slack::verify_token(&slack_api, &token)
                        .await
                        .map_err(ChannelError::upstream)?;
                    let message = format!(
                        "Đã kết nối Slack bot {} (team {})",
                        identity.user_id, identity.team
                    );
                    (Some(identity.user_id.clone()), message)
                }
                "whatsapp" => {
                    let identity = whatsapp::verify_token(&whatsapp_api, &token)
                        .await
                        .map_err(ChannelError::upstream)?;
                    let message = match &identity.verified_name {
                        Some(n) => format!("Đã kết nối WhatsApp Business \"{n}\" ({})", identity.display_phone_number),
                        None => format!("Đã kết nối WhatsApp {}", identity.display_phone_number),
                    };
                    (identity.verified_name.clone(), message)
                }
                "line" => {
                    let identity = line::verify_token(&line_api, &token)
                        .await
                        .map_err(ChannelError::upstream)?;
                    let message = if identity.display_name.is_empty() {
                        "Đã kết nối LINE Bot".to_string()
                    } else {
                        format!("Đã kết nối LINE Bot \"{}\"", identity.display_name)
                    };
                    (Some(identity.display_name.clone()), message)
                }
                "zalo" => {
                    let identity = zalo::verify_token(&zalo_api, &token)
                        .await
                        .map_err(ChannelError::upstream)?;
                    let message = if identity.name.is_empty() {
                        "Đã kết nối Zalo OA".to_string()
                    } else {
                        format!("Đã kết nối Zalo OA \"{}\"", identity.name)
                    };
                    (Some(identity.name.clone()), message)
                }
                _ => unreachable!("is_supported guard above"),
            };
            let _guard = self.write_lock.lock().map_err(|_| {
                ChannelError::new(500, "failed to save channel config")
            })?;
            // A reconnect rewrites this file: carry the auto-reply
            // binding over so re-pasting a token never silently
            // unbinds the owner's bot.
            let existing = self.load_channel(&id);
            self.save_channel(
                &id,
                &StoredChannel {
                    token,
                    bot_username: username.clone(),
                    connected_at: now_iso(),
                    bot_id: existing.as_ref().and_then(|s| s.bot_id.clone()),
                    auto_reply: existing.as_ref().map(|s| s.auto_reply).unwrap_or(false),
                    poll_channel_ids: existing
                        .as_ref()
                        .map(|s| s.poll_channel_ids.clone())
                        .unwrap_or_default(),
                    // BBP v2 fields (§10.4): a reconnect must not
                    // silently drop the account id or stored secrets
                    // either — same carry-over rule as the binding.
                    account_id: existing.as_ref().and_then(|s| s.account_id.clone()),
                    secrets: existing
                        .as_ref()
                        .map(|s| s.secrets.clone())
                        .unwrap_or_default(),
                    // BBP P2: a reconnect must not silently drop a
                    // recorded risk acknowledgement either.
                    risk_acknowledged: existing
                        .as_ref()
                        .map(|s| s.risk_acknowledged)
                        .unwrap_or(false),
                    risk_acknowledged_at: existing
                        .as_ref()
                        .and_then(|s| s.risk_acknowledged_at.clone()),
                    sender_allowlist: existing
                        .as_ref()
                        .map(|s| s.sender_allowlist.clone())
                        .unwrap_or_default(),
                },
            )
            .map_err(|e| ChannelError::new(500, e))?;
            Ok(ChannelConnectInfo {
                bot_username: username,
                message,
            })
        })
    }

    fn disconnect(&self, id: &str) -> Result<(), ChannelError> {
        if !KNOWN_CHANNELS.contains(&id) {
            return Err(ChannelError::not_found(format!("unknown channel: {id}")));
        }
        if !Self::is_supported(id) {
            return Err(ChannelError::bad_request(format!(
                "{} chưa hỗ trợ trong bản này",
                display_name(id)
            )));
        }
        let _guard = self
            .write_lock
            .lock()
            .map_err(|_| ChannelError::new(500, "failed to save channel config"))?;
        // Idempotent: removing a missing entry still succeeds.
        self.remove_channel(id);
        Ok(())
    }

    fn test(
        &self,
        id: &str,
        chat_id: Option<&str>,
        message: Option<&str>,
    ) -> BoxFuture<'_, Result<String, ChannelError>> {
        let id = id.to_string();
        let chat_id = chat_id.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        let message = message.map(|s| s.to_string());
        let (telegram_api, discord_api, messenger_api, slack_api, whatsapp_api, line_api, zalo_api, feishu_api) = (
            self.telegram_api.clone(),
            self.discord_api.clone(),
            self.messenger_api.clone(),
            self.slack_api.clone(),
            self.whatsapp_api.clone(),
            self.line_api.clone(),
            self.zalo_api.clone(),
            self.feishu_api.clone(),
        );
        Box::pin(async move {
            if !KNOWN_CHANNELS.contains(&id.as_str()) {
                return Err(ChannelError::not_found(format!("unknown channel: {id}")));
            }
            if !Self::is_supported(&id) {
                return Err(ChannelError::bad_request(format!(
                    "{} chưa hỗ trợ trong bản này",
                    display_name(&id)
                )));
            }
            let stored = self.stored_token(&id)?;
            let name = display_name(&id);
            match chat_id {
                Some(chat) => {
                    let text = message.unwrap_or_else(|| "Dias test message".to_string());
                    match id.as_str() {
                        "telegram" => {
                            let msg_id =
                                telegram::send_text(&telegram_api, &stored.token, &chat, &text)
                                    .await
                                    .map_err(ChannelError::upstream)?;
                            Ok(format!("Đã gửi tin nhắn test tới {chat} (message_id {msg_id})"))
                        }
                        "discord" => {
                            let msg_id =
                                discord::send_text(&discord_api, &stored.token, &chat, &text)
                                    .await
                                    .map_err(ChannelError::upstream)?;
                            Ok(format!(
                                "Đã gửi tin nhắn test tới Discord channel {chat} (message {msg_id})"
                            ))
                        }
                        "messenger" => {
                            let msg_id =
                                messenger::send_text(&messenger_api, &stored.token, &chat, &text)
                                    .await
                                    .map_err(ChannelError::upstream)?;
                            Ok(format!(
                                "Đã gửi tin nhắn test tới Messenger user {chat} (message {msg_id})"
                            ))
                        }
                        "slack" => {
                            let ts =
                                slack::send_text(&slack_api, &stored.token, &chat, &text)
                                    .await
                                    .map_err(ChannelError::upstream)?;
                            Ok(format!(
                                "Đã gửi tin nhắn test tới Slack channel {chat} (ts {ts})"
                            ))
                        }
                        "whatsapp" => {
                            let msg_id =
                                whatsapp::send_text(&whatsapp_api, &stored.token, &chat, &text)
                                    .await
                                    .map_err(ChannelError::upstream)?;
                            Ok(format!(
                                "Đã gửi tin nhắn test tới WhatsApp {chat} (message {msg_id})"
                            ))
                        }
                        "line" => {
                            line::send_text(&line_api, &stored.token, &chat, &text)
                                .await
                                .map_err(ChannelError::upstream)?;
                            Ok(format!("Đã gửi tin nhắn test tới LINE user {chat}"))
                        }
                        "zalo" => {
                            let msg_id =
                                zalo::send_text(&zalo_api, &stored.token, &chat, &text)
                                    .await
                                    .map_err(ChannelError::upstream)?;
                            Ok(format!(
                                "Đã gửi tin nhắn test tới Zalo user {chat} (message {msg_id})"
                            ))
                        }
                        "feishu" => {
                            // Send needs the credential PAIR: the
                            // app_id secret + the token (= app_secret).
                            let app_id = stored
                                .secret("app_id")
                                .filter(|s| !s.trim().is_empty())
                                .ok_or_else(|| {
                                    ChannelError::bad_request(
                                        "Feishu App ID chưa được lưu — hãy connect lại",
                                    )
                                })?;
                            let msg_id = feishu::send_text(
                                &feishu_api,
                                app_id,
                                &stored.token,
                                &chat,
                                &text,
                            )
                            .await
                            .map_err(ChannelError::upstream)?;
                            if msg_id.is_empty() {
                                Ok(format!("Đã gửi tin nhắn test tới Feishu chat {chat}"))
                            } else {
                                Ok(format!(
                                    "Đã gửi tin nhắn test tới Feishu chat {chat} (message {msg_id})"
                                ))
                            }
                        }
                        _ => unreachable!("is_supported guard above"),
                    }
                }
                None => {
                    // Re-verify the stored credential.
                    let detail = match id.as_str() {
                        "telegram" => {
                            let identity = telegram::verify_token(&telegram_api, &stored.token)
                                .await
                                .map_err(ChannelError::upstream)?;
                            match identity.username {
                                Some(u) => format!("@{u}"),
                                None => "bot".to_string(),
                            }
                        }
                        "discord" => {
                            let identity = discord::verify_token(&discord_api, &stored.token)
                                .await
                                .map_err(ChannelError::upstream)?;
                            format!("@{}", identity.username)
                        }
                        "messenger" => {
                            let page = messenger::verify_token(&messenger_api, &stored.token)
                                .await
                                .map_err(ChannelError::upstream)?;
                            if page.name.is_empty() {
                                "Page".to_string()
                            } else {
                                format!("\"{}\"", page.name)
                            }
                        }
                        "slack" => {
                            let identity = slack::verify_token(&slack_api, &stored.token)
                                .await
                                .map_err(ChannelError::upstream)?;
                            format!("bot {} (team {})", identity.user_id, identity.team)
                        }
                        "whatsapp" => {
                            let identity = whatsapp::verify_token(&whatsapp_api, &stored.token)
                                .await
                                .map_err(ChannelError::upstream)?;
                            identity.display_phone_number.clone()
                        }
                        "line" => {
                            let identity = line::verify_token(&line_api, &stored.token)
                                .await
                                .map_err(ChannelError::upstream)?;
                            if identity.display_name.is_empty() {
                                "Bot".to_string()
                            } else {
                                format!("\"{}\"", identity.display_name)
                            }
                        }
                        "zalo" => {
                            let identity = zalo::verify_token(&zalo_api, &stored.token)
                                .await
                                .map_err(ChannelError::upstream)?;
                            if identity.name.is_empty() {
                                "OA".to_string()
                            } else {
                                format!("\"{}\"", identity.name)
                            }
                        }
                        "feishu" => {
                            let app_id = stored
                                .secret("app_id")
                                .filter(|s| !s.trim().is_empty())
                                .ok_or_else(|| {
                                    ChannelError::bad_request(
                                        "Feishu App ID chưa được lưu — hãy connect lại",
                                    )
                                })?;
                            let identity = feishu::verify_credentials(
                                &feishu_api,
                                app_id,
                                &stored.token,
                            )
                            .await
                            .map_err(ChannelError::upstream)?;
                            if identity.app_name.is_empty() {
                                identity.open_id.clone()
                            } else {
                                format!("\"{}\"", identity.app_name)
                            }
                        }
                        _ => unreachable!("is_supported guard above"),
                    };
                    Ok(format!("Token hợp lệ — {name} {detail} đang hoạt động"))
                }
            }
        })
    }

    fn poll_updates(
        &self,
        id: &str,
        chat_id: Option<&str>,
        after: Option<&str>,
    ) -> BoxFuture<'_, Result<Vec<InboundMessage>, ChannelError>> {
        let id = id.to_string();
        let chat_id = chat_id.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        let after = after.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        let (telegram_api, discord_api) = (self.telegram_api.clone(), self.discord_api.clone());
        Box::pin(async move {
            if !KNOWN_CHANNELS.contains(&id.as_str()) {
                return Err(ChannelError::not_found(format!("unknown channel: {id}")));
            }
            if !Self::is_supported(&id) {
                return Err(ChannelError::bad_request(format!(
                    "{} chưa hỗ trợ trong bản này",
                    display_name(&id)
                )));
            }
            // Webhook-based channels drain the in-memory ingress queue
            // (populated by POST /api/channels/{id}/webhook).
            if matches!(id.as_str(), "messenger" | "whatsapp" | "line" | "zalo" | "feishu") {
                let _stored = self.stored_token(&id)?;
                let mut msgs = self.drain_webhook_queue(&id);
                if let Some(filter) = chat_id.as_deref() {
                    msgs.retain(|m| m.chat_id == filter);
                }
                if let Some(cursor) = after.as_deref() {
                    if let Some(pos) = msgs.iter().position(|m| m.id == cursor) {
                        msgs = msgs.split_off(pos + 1);
                    }
                }
                return Ok(msgs);
            }
            if id.as_str() == "slack" {
                // Honest 501: Slack ingress needs Socket Mode or Events API.
                let _stored = self.stored_token(&id)?;
                return Err(ChannelError::new(501, slack::poll_ingress_hint()));
            }
            let stored = self.stored_token(&id)?;
            match id.as_str() {
                "telegram" => {
                    let mut msgs = telegram::get_updates(
                        &telegram_api,
                        &stored.token,
                        after.as_deref(),
                        chat_id.as_deref(),
                    )
                    .await
                    .map_err(ChannelError::upstream)?;
                    // Resolve attached photos into real images while
                    // the token is at hand: consumers of the poll API
                    // receive the image itself (the shape chat turns
                    // use), never a platform file id. A failed download
                    // degrades to the text/caption only — it must not
                    // fail the whole poll.
                    for m in msgs.iter_mut() {
                        if let Some(fid) = m.image_file_id.take() {
                            if let Ok(img) =
                                telegram::download_photo(&telegram_api, &stored.token, &fid).await
                            {
                                m.images.push(img);
                            }
                        }
                    }
                    Ok(msgs)
                }
                "discord" => {
                    let channel = chat_id.ok_or_else(|| {
                        ChannelError::bad_request(
                            "Discord poll cần chat_id là channel id (ví dụ ?chat_id=123456789)",
                        )
                    })?;
                    let mut msgs = discord::poll_messages(
                        &discord_api,
                        &stored.token,
                        &channel,
                        after.as_deref(),
                    )
                    .await
                    .map_err(ChannelError::upstream)?;
                    // Same contract as Telegram photos: consumers get
                    // the image itself, never the pending CDN handle.
                    discord::resolve_images(&mut msgs).await;
                    Ok(msgs)
                }
                _ => unreachable!("is_supported guard above"),
            }
        })
    }

    /// Push inbound webhook messages into the per-channel queue.
    /// Called by the webhook routes after signature verification.
    fn push_webhook_messages(&self, id: &str, msgs: Vec<InboundMessage>) {
        if msgs.is_empty() {
            return;
        }
        if let Ok(mut q) = self.webhook_queue.lock() {
            let entry = q.entry(id.to_string()).or_default();
            entry.extend(msgs);
            // Cap the queue so a forgotten webhook can't grow unbounded.
            const MAX_QUEUE: usize = 500;
            if entry.len() > MAX_QUEUE {
                let excess = entry.len() - MAX_QUEUE;
                entry.drain(..excess);
            }
        }
    }

    /// Set the verify token used to validate inbound webhook requests
    /// (`hub.verify_token` for Messenger/WhatsApp). Stored in memory only.
    fn set_webhook_verify_token(&self, id: &str, token: &str) {
        if let Ok(mut m) = self.webhook_verify_tokens.lock() {
            if token.trim().is_empty() {
                m.remove(id);
            } else {
                m.insert(id.to_string(), token.trim().to_string());
            }
        }
    }

    /// Get the configured webhook verify token for a channel, if any.
    fn webhook_verify_token(&self, id: &str) -> Option<String> {
        self.webhook_verify_tokens
            .lock()
            .map(|m| m.get(id).cloned())
            .unwrap_or(None)
    }

    /// App secret for inbound webhook HMAC verification.
    ///
    /// Meta signs Messenger *and* WhatsApp webhooks with the same App
    /// secret (`X-Hub-Signature-256: sha256=<hex HMAC-SHA256(raw body)>`),
    /// so both channels share the secret saved via the Messenger OAuth
    /// setup (`messenger_oauth.json`, 0600). LINE (`X-Line-Signature`) and
    /// Zalo OA (`X-ZEvent-Signature`) need their channel/app secret stored
    /// before verification is possible — no storage exists for those yet,
    /// so the routes log a warning and accept the payload (documented
    /// backward-compat path) until the user configures one.
    fn webhook_app_secret(&self, id: &str) -> Option<String> {
        match id {
            "messenger" | "whatsapp" => self
                .messenger_oauth_config()
                .map(|c| c.app_secret)
                .filter(|s| !s.trim().is_empty()),
            _ => None,
        }
    }

    /// Get the stored raw token for a channel (for operation dispatch).
    /// Returns a ChannelError when not connected.
    fn channel_token(&self, id: &str) -> Result<String, ChannelError> {
        Ok(self.stored_token(id)?.token)
    }

    fn auto_reply_binding(&self, id: &str) -> Option<AutoReplyBinding> {
        let stored = self.load_channel(id)?;
        if !stored.auto_reply {
            return None;
        }
        let bot_id = stored.bot_id.as_deref()?.trim().to_string();
        if bot_id.is_empty() {
            return None;
        }
        Some(AutoReplyBinding {
            bot_id,
            sender_allowlist: stored.sender_allowlist.clone(),
            own_sender: stored
                .bot_username
                .clone()
                .filter(|s| !s.trim().is_empty()),
            // Normalize the owner's hand-edited list: trim blanks,
            // drop empties, dedupe (first occurrence wins).
            poll_channel_ids: {
                let mut seen = std::collections::HashSet::new();
                stored
                    .poll_channel_ids
                    .iter()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty() && seen.insert(s.clone()))
                    .collect()
            },
        })
    }

    fn binding(&self, id: &str) -> ChannelBinding {
        match self.load_channel(id) {
            Some(stored) => ChannelBinding {
                bot_id: stored
                    .bot_id
                    .map(|b| b.trim().to_string())
                    .filter(|b| !b.is_empty()),
                auto_reply: stored.auto_reply,
                sender_allowlist: stored.sender_allowlist.clone(),
            },
            None => ChannelBinding::default(),
        }
    }

    fn set_binding_allowlist(
        &self,
        id: &str,
        senders: Vec<crate::server::admission::AllowedSender>,
    ) -> Result<ChannelBinding, ChannelError> {
        // IDEA 2: same conventions as `set_risk_ack` — unknown id →
        // 404; a config we cannot parse is refused, never
        // overwritten; ONLY the `sender_allowlist` key is touched,
        // so the credential, binding and every unmodelled field
        // survive. An empty list removes the key (not enforced).
        if !KNOWN_CHANNELS.contains(&id) && !BRIDGE_PERSONAL_CHANNELS.contains(&id) {
            return Err(ChannelError::not_found(format!("unknown channel: {id}")));
        }
        let _guard = self
            .write_lock
            .lock()
            .map_err(|_| ChannelError::new(500, "failed to save channel config"))?;

        // Path 1: the per-channel file exists (any token state —
        // the raw-merge pattern of `set_risk_ack`).
        if let Some(path) = self.channel_path(id) {
            match fs::read_to_string(&path) {
                Ok(raw) => {
                    let mut value: Value = serde_json::from_str(&raw).map_err(|_| {
                        ChannelError::new(
                            500,
                            "channel config is not valid JSON — refusing to overwrite it",
                        )
                    })?;
                    let obj = value.as_object_mut().ok_or_else(|| {
                        ChannelError::new(
                            500,
                            "channel config is not a JSON object — refusing to overwrite it",
                        )
                    })?;
                    if senders.is_empty() {
                        obj.remove("sender_allowlist");
                    } else {
                        let v = serde_json::to_value(&senders).map_err(|e| {
                            ChannelError::new(500, format!("failed to serialize allowlist: {e}"))
                        })?;
                        obj.insert("sender_allowlist".to_string(), v);
                    }
                    let text = serde_json::to_string_pretty(&value).map_err(|e| {
                        ChannelError::new(500, format!("failed to serialize channel config: {e}"))
                    })?;
                    let filename = safe_filename(id).ok_or_else(|| {
                        ChannelError::new(500, format!("invalid channel id: {id}"))
                    })?;
                    atomic_write_secret(&self.channels_dir, &filename, &text).map_err(|e| {
                        ChannelError::new(500, format!("failed to save channel config: {e}"))
                    })?;
                    return Ok(self.binding(id));
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    return Err(ChannelError::new(
                        500,
                        format!("failed to read channel config: {e}"),
                    ));
                }
            }
        }

        // Path 2: legacy single-file config — round-trip the struct.
        if let Some(mut stored) = load_stored_channel_raw_from(&self.base_dir, id) {
            stored.sender_allowlist = senders;
            self.save_channel(id, &stored)
                .map_err(|e| ChannelError::new(500, e))?;
            return Ok(self.binding(id));
        }

        Err(ChannelError::bad_request(format!(
            "{} chưa được kết nối — hãy connect trước khi đặt danh sách người gửi",
            display_name(id)
        )))
    }

    fn set_binding(
        &self,
        id: &str,
        bot_id: Option<&str>,
        auto_reply: bool,
    ) -> Result<ChannelBinding, ChannelError> {
        if !KNOWN_CHANNELS.contains(&id) && !BRIDGE_PERSONAL_CHANNELS.contains(&id) {
            return Err(ChannelError::not_found(format!("unknown channel: {id}")));
        }
        // Bridge-personal channels (BBP) are binding-supported
        // additively: their stored config files are registry-managed
        // even though they have no legacy token connect flow.
        if !Self::is_supported(id) && !BRIDGE_PERSONAL_CHANNELS.contains(&id) {
            return Err(ChannelError::bad_request(format!(
                "{} chưa hỗ trợ trong bản này",
                display_name(id)
            )));
        }
        let bot_id = bot_id.map(str::trim).filter(|s| !s.is_empty());
        if auto_reply && bot_id.is_none() {
            return Err(ChannelError::bad_request(
                "auto_reply cần một bot_id — hãy chọn bot trước khi bật tự động trả lời",
            ));
        }
        let _guard = self.write_lock.lock().map_err(|_| {
            ChannelError::new(500, "failed to save channel config")
        })?;

        // Path 1: the per-channel file is the effective config (the
        // common case — everything `connect` writes). Merge at the
        // raw-JSON level and touch ONLY the two binding keys, so the
        // token and every other field — including keys this build
        // doesn't model — survive byte-for-byte in value.
        if let Some(path) = self.channel_path(id) {
            match fs::read_to_string(&path) {
                Ok(raw) => {
                    // A file we cannot parse might still hold the
                    // only copy of a credential: refuse rather than
                    // overwrite it.
                    let mut value: Value = serde_json::from_str(&raw).map_err(|_| {
                        ChannelError::new(
                            500,
                            "channel config is not valid JSON — refusing to overwrite it",
                        )
                    })?;
                    let obj = value.as_object_mut().ok_or_else(|| {
                        ChannelError::new(
                            500,
                            "channel config is not a JSON object — refusing to overwrite it",
                        )
                    })?;
                    let file_has_token = obj
                        .get("token")
                        .and_then(Value::as_str)
                        .map(|t| !t.trim().is_empty())
                        .unwrap_or(false);
                    if file_has_token {
                        match bot_id {
                            Some(b) => {
                                obj.insert(
                                    "bot_id".to_string(),
                                    Value::String(b.to_string()),
                                );
                            }
                            None => {
                                obj.remove("bot_id");
                            }
                        }
                        if auto_reply {
                            obj.insert("auto_reply".to_string(), Value::Bool(true));
                        } else {
                            obj.remove("auto_reply");
                        }
                        let text =
                            serde_json::to_string_pretty(&value).map_err(|e| {
                                ChannelError::new(
                                    500,
                                    format!("failed to serialize channel config: {e}"),
                                )
                            })?;
                        let filename = safe_filename(id).ok_or_else(|| {
                            ChannelError::new(500, format!("invalid channel id: {id}"))
                        })?;
                        atomic_write_secret(&self.channels_dir, &filename, &text)
                            .map_err(|e| {
                                ChannelError::new(
                                    500,
                                    format!("failed to save channel config: {e}"),
                                )
                            })?;
                        return Ok(self.binding(id));
                    }
                    // File exists but carries no usable token — it is
                    // not the effective config; fall through to the
                    // legacy source below.
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    return Err(ChannelError::new(
                        500,
                        format!("failed to read channel config: {e}"),
                    ));
                }
            }
        }

        // Path 2: the effective config lives in the legacy single
        // file. Round-trip the loaded struct (token included) through
        // `save_channel`, which migrates it into the per-channel file
        // and scrubs the legacy entry.
        match self.load_channel(id) {
            Some(mut stored) => {
                stored.bot_id = bot_id.map(str::to_string);
                stored.auto_reply = auto_reply;
                self.save_channel(id, &stored)
                    .map_err(|e| ChannelError::new(500, e))?;
                Ok(ChannelBinding {
                    bot_id: stored.bot_id.clone(),
                    auto_reply: stored.auto_reply,
                    sender_allowlist: stored.sender_allowlist.clone(),
                })
            }
            None => Err(ChannelError::bad_request(format!(
                "{} chưa được kết nối — hãy connect trước khi gắn bot",
                display_name(id)
            ))),
        }
    }

    fn risk_ack(&self, id: &str) -> RiskAck {
        match load_stored_channel_raw_from(&self.base_dir, id) {
            Some(stored) if stored.risk_acknowledged => RiskAck {
                acknowledged: true,
                acknowledged_at: stored.risk_acknowledged_at.clone(),
            },
            _ => RiskAck::default(),
        }
    }

    fn set_risk_ack(&self, id: &str, acknowledged: bool) -> Result<RiskAck, ChannelError> {
        // Same conventions as `set_binding`: unknown id → 404 with
        // the same message; a config we cannot parse is refused,
        // never overwritten. The bridge-personal ids are known here
        // additively (they have no legacy connect flow, and the ack
        // is step 1 of their connect flow — before any credential
        // exists).
        if !KNOWN_CHANNELS.contains(&id) && !BRIDGE_PERSONAL_CHANNELS.contains(&id) {
            return Err(ChannelError::not_found(format!("unknown channel: {id}")));
        }
        let _guard = self
            .write_lock
            .lock()
            .map_err(|_| ChannelError::new(500, "failed to save channel config"))?;
        let at = if acknowledged { Some(now_iso()) } else { None };

        // Path 1: the per-channel file exists (any token state —
        // the ack store predates credentials for bridge channels).
        // Merge at the raw-JSON level and touch ONLY the two risk
        // keys, exactly like `set_binding` touches only its two.
        if let Some(path) = self.channel_path(id) {
            match fs::read_to_string(&path) {
                Ok(raw) => {
                    let mut value: Value = serde_json::from_str(&raw).map_err(|_| {
                        ChannelError::new(
                            500,
                            "channel config is not valid JSON — refusing to overwrite it",
                        )
                    })?;
                    let obj = value.as_object_mut().ok_or_else(|| {
                        ChannelError::new(
                            500,
                            "channel config is not a JSON object — refusing to overwrite it",
                        )
                    })?;
                    if acknowledged {
                        obj.insert(
                            "risk_acknowledged".to_string(),
                            Value::Bool(true),
                        );
                        obj.insert(
                            "risk_acknowledged_at".to_string(),
                            Value::String(at.clone().unwrap_or_default()),
                        );
                    } else {
                        obj.remove("risk_acknowledged");
                        obj.remove("risk_acknowledged_at");
                    }
                    let text = serde_json::to_string_pretty(&value).map_err(|e| {
                        ChannelError::new(500, format!("failed to serialize channel config: {e}"))
                    })?;
                    let filename = safe_filename(id).ok_or_else(|| {
                        ChannelError::new(500, format!("invalid channel id: {id}"))
                    })?;
                    atomic_write_secret(&self.channels_dir, &filename, &text).map_err(|e| {
                        ChannelError::new(500, format!("failed to save channel config: {e}"))
                    })?;
                    return Ok(RiskAck {
                        acknowledged,
                        acknowledged_at: at,
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    return Err(ChannelError::new(
                        500,
                        format!("failed to read channel config: {e}"),
                    ));
                }
            }
        }

        // Path 2: the effective config lives in the legacy single
        // file (raw load: an ack must find it even without a token).
        // Round-trip through `save_channel`, which migrates it into
        // the per-channel file and scrubs the legacy entry.
        if let Some(mut stored) = load_stored_channel_raw_from(&self.base_dir, id) {
            stored.risk_acknowledged = acknowledged;
            stored.risk_acknowledged_at = at.clone();
            self.save_channel(id, &stored)
                .map_err(|e| ChannelError::new(500, e))?;
            return Ok(RiskAck {
                acknowledged,
                acknowledged_at: at,
            });
        }

        // Path 3: no config anywhere. For bridge-personal channels
        // the ack IS the first config write (it precedes QR login),
        // so create the file — with a placeholder token in the
        // "…-configured" convention the bridge channels already use,
        // so the token-gated loaders (binding, supervisor spawn)
        // resolve it like any other bridge config. Legacy channels
        // keep `set_binding`'s answer: connect first.
        if BRIDGE_PERSONAL_CHANNELS.contains(&id) {
            let stored = StoredChannel {
                token: "pending-login".to_string(),
                bot_username: None,
                connected_at: now_iso(),
                bot_id: None,
                auto_reply: false,
                poll_channel_ids: Vec::new(),
                account_id: None,
                secrets: HashMap::new(),
                risk_acknowledged: acknowledged,
                risk_acknowledged_at: at.clone(),
                sender_allowlist: Vec::new(),
            };
            self.save_channel(id, &stored)
                .map_err(|e| ChannelError::new(500, e))?;
            return Ok(RiskAck {
                acknowledged,
                acknowledged_at: at,
            });
        }
        Err(ChannelError::bad_request(format!(
            "{} chưa được kết nối — hãy connect trước khi xác nhận rủi ro",
            display_name(id)
        )))
    }

    fn set_channel_secret(
        &self,
        id: &str,
        key: &str,
        value: &str,
    ) -> Result<(), ChannelError> {
        // BBP P4 (additive): persist ONE named secret (Slack's
        // app-level token) into the stored channel's `secrets`
        // map. Same conventions as `set_binding`/`set_risk_ack`:
        // unknown id → 404; a config we cannot parse is refused,
        // never overwritten; only the one secret key is touched,
        // so the credential, binding, other secrets and every
        // unmodelled field survive. A reconnect WITHOUT the
        // secret preserves the stored one via `connect`'s existing
        // secrets carry-over — this method is only called when a
        // new value was actually supplied.
        if !KNOWN_CHANNELS.contains(&id) {
            return Err(ChannelError::not_found(format!("unknown channel: {id}")));
        }
        if key.trim().is_empty() || value.trim().is_empty() {
            return Err(ChannelError::bad_request("secret key and value are required"));
        }
        let _guard = self
            .write_lock
            .lock()
            .map_err(|_| ChannelError::new(500, "failed to save channel config"))?;

        // Path 1: the per-channel file is the effective config.
        // Merge at the raw-JSON level and touch ONLY
        // `secrets.<key>`.
        if let Some(path) = self.channel_path(id) {
            match fs::read_to_string(&path) {
                Ok(raw) => {
                    let mut doc: Value = serde_json::from_str(&raw).map_err(|_| {
                        ChannelError::new(
                            500,
                            "channel config is not valid JSON — refusing to overwrite it",
                        )
                    })?;
                    let obj = doc.as_object_mut().ok_or_else(|| {
                        ChannelError::new(
                            500,
                            "channel config is not a JSON object — refusing to overwrite it",
                        )
                    })?;
                    let secrets = obj
                        .entry("secrets".to_string())
                        .or_insert_with(|| Value::Object(serde_json::Map::new()));
                    let secrets_obj = secrets.as_object_mut().ok_or_else(|| {
                        ChannelError::new(
                            500,
                            "channel config secrets is not a JSON object — refusing to overwrite it",
                        )
                    })?;
                    secrets_obj.insert(key.to_string(), Value::String(value.to_string()));
                    let text = serde_json::to_string_pretty(&doc).map_err(|e| {
                        ChannelError::new(
                            500,
                            format!("failed to serialize channel config: {e}"),
                        )
                    })?;
                    let filename = safe_filename(id).ok_or_else(|| {
                        ChannelError::new(500, format!("invalid channel id: {id}"))
                    })?;
                    atomic_write_secret(&self.channels_dir, &filename, &text).map_err(|e| {
                        ChannelError::new(
                            500,
                            format!("failed to save channel config: {e}"),
                        )
                    })?;
                    return Ok(());
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    return Err(ChannelError::new(
                        500,
                        format!("failed to read channel config: {e}"),
                    ));
                }
            }
        }

        // Path 2: the effective config lives in the legacy single
        // file. Round-trip the loaded struct (token included)
        // through `save_channel`, which migrates it into the
        // per-channel file and scrubs the legacy entry.
        match load_stored_channel_raw_from(&self.base_dir, id) {
            Some(mut stored) => {
                stored
                    .secrets
                    .insert(key.to_string(), value.to_string());
                self.save_channel(id, &stored)
                    .map_err(|e| ChannelError::new(500, e))?;
                Ok(())
            }
            None => Err(ChannelError::bad_request(format!(
                "{} chưa được kết nối — hãy connect trước khi lưu secret",
                display_name(id)
            ))),
        }
    }

    /// Read one named secret from the stored config (raw loader:
    /// a staged, not-yet-connected Feishu config's `app_id` must be
    /// readable before any token exists). The value is a credential
    /// and is never logged or returned by any API.
    fn channel_secret(&self, id: &str, key: &str) -> Option<String> {
        load_stored_channel_raw_from(&self.base_dir, id)?
            .secret(key)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
    }

    fn connect_feishu(
        &self,
        app_id: &str,
        app_secret: &str,
        verification_token: Option<&str>,
        encrypt_key: Option<&str>,
    ) -> BoxFuture<'_, Result<ChannelConnectInfo, ChannelError>> {
        let app_id = app_id.to_string();
        let app_secret = app_secret.to_string();
        let verification_token = verification_token.map(|s| s.to_string());
        let encrypt_key = encrypt_key.map(|s| s.to_string());
        Box::pin(async move {
            self.verify_and_persist_feishu(
                &app_id,
                &app_secret,
                verification_token.as_deref(),
                encrypt_key.as_deref(),
            )
            .await
        })
    }

    fn feishu_stage_app_id(&self, app_id: &str) -> Result<(), ChannelError> {
        self.stage_feishu_app_id(app_id)
    }

    /// API base override for a channel (used by bot tools).
    fn channel_api_base(&self, id: &str) -> String {
        match id {
            "telegram" => self.telegram_api.clone(),
            "discord" => self.discord_api.clone(),
            "messenger" => self.messenger_api.clone(),
            "slack" => self.slack_api.clone(),
            "whatsapp" => self.whatsapp_api.clone(),
            "line" => self.line_api.clone(),
            "zalo" => self.zalo_api.clone(),
            "feishu" => self.feishu_api.clone(),
            _ => String::new(),
        }
    }

    fn messenger_oauth_config(&self) -> Option<MessengerOAuthConfig> {
        self.load_oauth_config()
    }

    fn save_messenger_oauth_config(
        &self,
        app_id: &str,
        app_secret: &str,
    ) -> Result<(), ChannelError> {
        let _guard = self
            .write_lock
            .lock()
            .map_err(|_| ChannelError::new(500, "failed to save oauth config"))?;
        self.save_oauth_config(app_id, app_secret)
            .map_err(ChannelError::bad_request)
    }

    fn messenger_oauth_start(&self, redirect_uri: &str) -> Result<String, ChannelError> {
        self.oauth_start(redirect_uri)
    }

    fn messenger_oauth_callback(
        &self,
        code: &str,
        state: &str,
        redirect_uri: &str,
    ) -> BoxFuture<'_, Result<String, ChannelError>> {
        let code = code.to_string();
        let state = state.to_string();
        let redirect_uri = redirect_uri.to_string();
        Box::pin(async move {
            self.oauth_callback(&code, &state, &redirect_uri).await
        })
    }
}

// ---------------------------------------------------------------------------
// Tests — never touch the real platform APIs; local mock servers stand in.
// ---------------------------------------------------------------------------


#[cfg(test)]
mod tests;
