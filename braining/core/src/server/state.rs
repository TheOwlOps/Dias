//! Shared server state and the injection traits other workers implement.
//!
//! `AppState` is `Clone` (everything behind it is `Arc`) so Axum can share it
//! across handlers. The traits are object-safe (`dyn`-compatible); the
//! default implementations live in [`super::defaults`].

use std::{
    collections::{BTreeSet, HashMap, VecDeque},
    future::Future,
    path::PathBuf,
    pin::Pin,
    sync::{Arc, Mutex},
    time::Instant,
};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Boxed future shorthand used by the object-safe async trait methods.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Mirrors Python `MAX_BODY_BYTES` (1 MiB request-body cap).
/// Global request-body cap. Sized for vision turns: up to 4 images
/// at ~8 MiB each would be far larger; the chat route validates
/// images separately (see server::attachments), this cap is the
/// coarse DoS guard for a local-first backend.
pub const MAX_BODY_BYTES: usize = 12 * 1024 * 1024;
/// Mirrors Python `_LOG_MAX`: the /api/logs ring buffer keeps 200 entries.
pub const LOG_MAX: usize = 200;
/// Mirrors Python `_ACTIVITY_FRESH_SEC`: newest event within this window
/// counts as the "current" activity.
pub const ACTIVITY_FRESH_SEC: i64 = 30;
/// Mirrors Python `CHAT_STRATEGIES`.
pub const CHAT_STRATEGIES: &[&str] = &["auto", "react", "dag", "mass"];
/// Mirrors Python `KNOWN_CHANNELS`: the fixed channel list for
/// `GET /api/channels/status`.
pub const KNOWN_CHANNELS: &[&str] = &[
    "telegram", "discord", "slack", "whatsapp", "line", "feishu", "zalo", "messenger",
];

/// Mirrors Python `CHANNEL_CREDENTIAL_HINT`: the honest "why not connected"
/// detail shown per channel when the daemon cannot deliver.
pub fn channel_credential_hint(name: &str) -> &'static str {
    match name {
        "telegram" => "TELEGRAM_BOT_TOKEN not set",
        "discord" => "discord token not given to the gateway daemon",
        "slack" => "DIAS_SLACK_BOT_TOKEN not set",
        "whatsapp" => "DIAS_WHATSAPP_TOKEN not set",
        "line" => "DIAS_LINE_CHANNEL_TOKEN not set",
        "feishu" => "DIAS_FEISHU_APP_ID / DIAS_FEISHU_APP_SECRET not set",
        "zalo" => "DIAS_ZALO_OA_ACCESS_TOKEN not set",
        "messenger" => "DIAS_MESSENGER_PAGE_TOKEN not set",
        _ => "not configured",
    }
}

// ---------------------------------------------------------------------------
// Chat
// ---------------------------------------------------------------------------

/// Which tools a turn may use. Bot turns resolve to `All` or
/// `DenyOnly` (owner rule: every bot gets every tool; the bot record's
/// `denied_tools` is the only per-bot restriction, and its stored
/// `allowed_tools` no longer gates — see `resolve_bot_context`).
/// `Allow` survives only for internal restricted turns that are not
/// bot turns at all (tool-less compaction / memory-extraction calls)
/// and for transforms like the research-depth gate.
#[derive(Clone, Debug)]
pub enum BotTools {
    /// Full toolset.
    All,
    /// Explicit allowlist (internal restricted turns only).
    Allow(Vec<String>),
    /// All tools except these (deny-only bot).
    DenyOnly(Vec<String>),
}

impl BotTools {
    pub(crate) fn allows(&self, name: &str) -> bool {
        match self {
            Self::All => true,
            Self::Allow(list) => list.iter().any(|t| t == name),
            Self::DenyOnly(list) => !list.iter().any(|t| t == name),
        }
    }
}

/// Input for one agent turn.
#[derive(Clone, Debug)]
pub struct TurnRequest {
    pub prompt: String,
    pub strategy: String,
    pub session_id: String,
    pub system_prompt: Option<String>,
    /// Byte offset in `system_prompt` where its stable region ends
    /// (see `compose_system_prompt` in routes::chat): the harness
    /// seats the ToolDeck index there instead of appending it after
    /// the volatile tail, so the index joins the cross-turn cached
    /// prefix. `None` → the index is appended at the end, the
    /// historical seating.
    pub tool_index_at: Option<usize>,
    pub tools: BotTools,
    /// Optional sink for real-time turn progress. The chat route wires this
    /// to the SSE stream so the UI's Thoughts timeline shows each real step
    /// (reasoning → tool calls → writing). `None` → the turn runs silently.
    pub progress: Option<tokio::sync::mpsc::UnboundedSender<crate::harness::TurnPhase>>,
    /// Per-bot provider override. When `Some`, this turn calls that provider
    /// (and model) instead of the global active provider — each bot can have
    /// its own provider/model. `None` = use the global active provider.
    pub provider_override: Option<ProviderOverride>,
    /// Legacy composer mode ("chat" / "cowork"). The mode toggle
    /// was removed 2026-10-26 — routing is fully automatic in the
    /// harness and this field is always `None` at every boundary;
    /// it stays only so existing constructors keep compiling.
    pub mode: Option<String>,
    /// The bot this turn speaks as, when it belongs to one — used for
    /// per-bot usage attribution. `None` for the user's main chat.
    pub bot_id: Option<String>,
    /// Force the full agent loop even when the prompt looks like
    /// chitchat. Set by the 1:1 routes for the Primary Bot's turns:
    /// the chitchat fast path has
    /// no tools, so a delegation-shaped greeting ("ask the team
    /// about X") classified as chitchat would leave the primary
    /// unable to call `dm_bot` that turn. `false` everywhere else —
    /// routing stays fully automatic.
    pub force_agent: bool,
    /// Images the user attached to this turn's message (vision input).
    /// Empty for text-only turns.
    pub images: Vec<crate::harness::types::MessageImage>,
}

/// Which provider/model a single turn should use instead of the global default.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct ProviderOverride {
    pub provider_id: String,
    pub model: Option<String>,
}

/// Output of one agent turn. Serialized as
/// `{reply, session_id, strategy, errors}` — the exact shape the frontend's
/// `parseChatReply` requires.
#[derive(Clone, Debug, Default)]
pub struct TurnResult {
    pub reply: String,
    pub strategy: String,
    pub errors: Map<String, Value>,
}

/// Why a chat turn could not run.
#[derive(Clone, Debug)]
pub enum TurnError {
    /// No brain wired — the server answers 503 like Python's
    /// `"agent brain not configured"`.
    NotConfigured,
    /// The turn itself failed.
    Failed(String),
    /// The turn failed on a provider call whose STRUCTURED error
    /// survived the trip (kind, reset time, provider). `msg` is the
    /// same text `Failed` would have carried; routes use `err` to
    /// render the precise user-facing guidance for the kind.
    FailedWithLlm {
        msg: String,
        err: crate::harness::types::LlmError,
    },
}

/// The agent backend (Python: `DiasAPI` + injected `brain`/`loop`/`daemon`).
pub trait Harness: Send + Sync {
    /// LLM model name reported by `GET /api/health`; `None` → "unconfigured".
    fn model_name(&self) -> Option<String> {
        None
    }

    /// Whether the gateway daemon can deliver to `channel`
    /// (drives `GET /api/channels/status`).
    fn can_deliver(&self, _channel: &str) -> bool {
        false
    }

    /// Restore a ReAct session before the turn. `Err` → 500
    /// `"failed to load session: ..."`.
    fn load_session(&self, _session_id: &str) -> Result<(), String> {
        Ok(())
    }

    /// `false` when no brain is wired — `/api/chat` answers 503 without
    /// taking the turn lock, mirroring Python's `brain is None` check.
    fn is_configured(&self) -> bool {
        true
    }

    /// Run one chat turn.
    fn run_turn(&self, req: TurnRequest) -> BoxFuture<'_, Result<TurnResult, TurnError>>;

    /// Last DAG run nodes for `GET /api/dag/status`. Empty when the brain
    /// records no last-run state (the honest Python behaviour).
    fn dag_nodes(&self) -> Vec<DagNode> {
        Vec::new()
    }
}

/// One DAG node in the `GET /api/dag/status` contract shape.
#[derive(Clone, Debug, Serialize)]
pub struct DagNode {
    pub id: String,
    pub name: String,
    pub status: String,
    pub dependencies: Vec<String>,
}

// ---------------------------------------------------------------------------
// Tools
// ---------------------------------------------------------------------------

/// Tool metadata for `GET /api/tools`: `{name, description, group}`.
#[derive(Clone, Debug)]
pub struct ToolInfo {
    pub name: String,
    pub description: String,
    pub group: String,
}

/// Tool registry (Python: `AgentEnvironment.get_tools()`).
pub trait ToolRegistry: Send + Sync {
    fn list_tools(&self) -> Vec<ToolInfo>;
    /// Run one tool. `Ok` carries the stringified result, `Err` the error
    /// message — both map to HTTP 200 with `{ok: true/false, ...}` exactly
    /// like Python's `_handle_tool_run`.
    fn run_tool(&self, name: &str, args: &Map<String, Value>) -> BoxFuture<'_, Result<String, String>>;
}

// ---------------------------------------------------------------------------
// Providers
// ---------------------------------------------------------------------------

/// Provider metadata (Python: `ProviderManager.list_providers()` item).
/// Never carries secrets; the route adds `has_key` itself.
#[derive(Clone, Debug)]
pub struct ProviderMeta {
    pub id: String,
    pub name: String,
    pub models: Vec<String>,
    pub needs_key: bool,
    pub default_base_url: String,
    pub show_base_url: bool,
    pub allow_custom_model: bool,
}

/// `POST /api/providers/config` body.
#[derive(Clone)]
pub struct ProviderConfig {
    pub provider_id: String,
    pub api_key: String,
    pub model: String,
    pub base_url: Option<String>,
    /// Reasoning effort (`"low"`/`"medium"`/`"high"`); `None`/empty clears
    /// it back to the provider default. `Some("")` keeps the stored value
    /// (mirrors the api_key "keep existing" sentinel).
    pub effort: Option<String>,
}

impl std::fmt::Debug for ProviderConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProviderConfig")
            .field("provider_id", &self.provider_id)
            .field("api_key", &"<redacted>")
            .field("model", &self.model)
            .field("base_url", &self.base_url)
            .finish()
    }
}

/// Config-save failure, mapped to the same status codes as Python.
#[derive(Clone, Debug)]
pub enum ProviderConfigError {
    /// 400 `"unknown provider: {id}"` (Python: `UnknownProviderError`).
    UnknownProvider(String),
    /// 400 with the message (Python: `ValueError`).
    Invalid(String),
    /// 500 `"failed to save provider config"`.
    Internal(String),
}

/// `GET /api/providers/ollama/status` shape.
#[derive(Clone, Debug, Serialize)]
pub struct OllamaStatus {
    pub running: bool,
    pub models: Vec<String>,
}

/// Provider registry (Python: `providers.manager.ProviderManager`).
pub trait ProviderRegistry: Send + Sync {
    fn list_providers(&self) -> Vec<ProviderMeta>;
    fn has_key(&self, id: &str) -> bool;
    /// Last 4 chars of saved key (e.g. "••••abcd") — proves a real key is
    /// stored without exposing it. Default: None.
    fn key_hint(&self, _id: &str) -> Option<String> {
        None
    }
    fn active_provider(&self) -> Option<String>;
    fn save_config(&self, cfg: ProviderConfig) -> Result<(), ProviderConfigError>;
    /// Stored reasoning effort for a provider (`"low"`/`"medium"`/`"high"`),
    /// or `None` when unset (provider default).
    fn provider_effort(&self, _id: &str) -> Option<String> {
        None
    }
    /// Saved model id for a provider (not secret — safe to return to the UI
    /// so the form can show it). `None` when unset.
    fn provider_model(&self, _id: &str) -> Option<String> {
        None
    }
    /// Saved base URL for a provider (not secret). `None` when unset.
    fn provider_base_url(&self, _id: &str) -> Option<String> {
        None
    }
    /// Returns `(ok, message)`; `Err` → 500 `"failed to test provider connection"`.
    fn test_connection(&self, id: &str) -> BoxFuture<'_, Result<(bool, String), String>>;
    /// Probe a CANDIDATE config (values currently in a form, not yet
    /// saved) WITHOUT persisting anything: storage is never written and
    /// the active provider never changes, whether the probe passes or
    /// fails. Empty candidate fields fall back to the stored values
    /// (the same "keep existing" sentinels as `save_config`), so a form
    /// can test an untouched key field against the saved key.
    /// Default: probe the stored config (registries with no candidate
    /// support).
    fn test_candidate(
        &self,
        cfg: ProviderConfig,
    ) -> BoxFuture<'_, Result<(bool, String), String>> {
        let id = cfg.provider_id.clone();
        Box::pin(async move { self.test_connection(&id).await })
    }
    /// Probes the local Ollama daemon; never fails — answers
    /// `{running: false, models: []}` when Ollama is down.
    fn ollama_status(&self) -> BoxFuture<'_, OllamaStatus>;
}

// ---------------------------------------------------------------------------
// Storage: bots, groups, marketplace state
// ---------------------------------------------------------------------------

/// Custom bot row — the exact `GET /api/bots` item shape the frontend's
/// `parseBot` requires (`created_at`/`updated_at` included).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Bot {
    pub id: String,
    pub name: String,
    pub description: String,
    pub system_prompt: String,
    pub avatar_emoji: String,
    /// Chosen blob avatar shape (`flower`/`blob`/`hat`/`amoeba`/`squircle`/
    /// `drop`/`gem`/`star`/`cloud`/`oval`/`wave`/`puff`).
    /// `None` = derive from the id hash.
    #[serde(default)]
    pub avatar_variant: Option<String>,
    /// Chosen avatar body color (`#rrggbb`). `None` = derive from the
    /// id hash (palette color).
    #[serde(default)]
    pub avatar_color: Option<String>,
    pub allowed_tools: Vec<String>,
    pub denied_tools: Vec<String>,
    pub channel_bindings: Vec<String>,
    /// SSH host ids this bot may use (host book lives in
    /// `crate::ssh`). Empty = no SSH access. Set per bot, mirroring
    /// `channel_bindings`.
    #[serde(default)]
    pub ssh_host_ids: Vec<String>,
    /// External agent ids this bot may delegate to (agent book lives in crate dias_agents). Empty = no external-agent access.
    #[serde(default)]
    pub external_agent_ids: Vec<String>,
    /// Skill names assigned to this bot. The bot's own skills get their
    /// full guides injected into its system prompt (progressive
    /// disclosure); other installed skills stay catalog-only.
    #[serde(default)]
    pub skill_names: Vec<String>,
    /// Provider this bot calls. `None` = use the global active provider.
    #[serde(default)]
    pub provider_id: Option<String>,
    /// Model this bot uses with its provider. `None` = provider default.
    #[serde(default)]
    pub model: Option<String>,
    /// Sender allowlist for admission at intake (IDEA 2): who may
    /// give this bot work from external sources (channel messages,
    /// routine triggers). Empty = NOT enforced (pre-IDEA-2 behavior).
    /// Owner-set via the desktop API only — no bot tool can edit it.
    #[serde(default)]
    pub sender_allowlist: Vec<super::admission::AllowedSender>,
    /// Key of the template this bot was minted from (a builtin
    /// `BOT_TEMPLATES` key or a user-published template key), set only
    /// by the template "use" flow. Directly-created bots keep `None`.
    /// Omitted from the serialized form when unset, so legacy bots
    /// (whose stored JSON has no such key) load as `None` and
    /// re-serialize unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template_key: Option<String>,
    /// Initiative-lite per-bot override (see `server::initiative`):
    /// `Some(true/false)` = this bot explicitly opted in/out;
    /// `None` = follow the global default (kv `settings.initiative`,
    /// itself default OFF). Owner-set via the desktop API only.
    /// Omitted from the serialized form when unset, like
    /// `template_key`, so legacy bots load and re-serialize
    /// unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initiative_enabled: Option<bool>,
    /// Super Agent profile (see `server::super_agent`): `Some(true)`
    /// = the whole Super package is applied to this bot (Goal Runner
    /// on with its configured budgets, Initiative override on,
    /// dispatch granted to every registered external agent);
    /// `Some(false)` = the owner turned it off; `None` = a legacy
    /// bot that predates the profile — the boot migration upgrades
    /// it to `Some(true)`. Owner-set via the desktop API only.
    /// Omitted from the serialized form when unset, like
    /// `initiative_enabled`, so legacy bots load and re-serialize
    /// unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub super_agent: Option<bool>,
    /// Proactive Messages per-bot override (see
    /// `server::proactive`): `Some(true/false)` = this bot
    /// explicitly opted in/out; `None` = follow the Super Agent
    /// fallback (Super bots default ON) and then the global
    /// default (kv `settings.proactive`, itself default OFF).
    /// Owner-set via the desktop API only. Omitted from the
    /// serialized form when unset, like `initiative_enabled`, so
    /// legacy bots load and re-serialize unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proactive_enabled: Option<bool>,
    pub created_at: String,
    pub updated_at: String,
    pub is_active: bool,
}

/// Avatar shapes of the built-in avatar system, in the same
/// order the frontend uses, followed by legacy shape names from
/// earlier avatar systems. Legacy names stay accepted so bots
/// created before this system keep validating; the frontend maps
/// them onto current shapes when rendering.
pub const AVATAR_VARIANTS: &[&str] = &[
    "blob", "pebble", "squircle", "tablet", "capsule",
    "cylinder", "hex", "dome", "arch",
    // Expansion-pack silhouettes (frontend keys; the renderer
    // maps them onto the avatar engine's etoile/carre/diamant/…).
    // Chosen to never collide with a legacy name below, so a
    // stored variant keeps rendering the shape it was saved with.
    "nova", "square", "diamond", "pentagon", "octagon", "heart",
    "sun", "bloom", "ellipse", "pill", "pear", "goo",
    "circle", "triangle", "hexagon", "droplet", "flower", "hat",
    "amoeba", "drop", "star", "oval", "wave", "puff",
    "bean", "egg", "gem", "crystal", "wedge", "shield", "cloud",
    "teardrop", "leaf",
];

/// Avatar faces (eye expressions) of the built-in avatar system,
/// in the same order the frontend uses. A variant is stored as
/// `<shape>` or `<shape>.<face>`.
pub const AVATAR_FACES: &[&str] = &[
    "neutral", "attentive", "surprised", "excited", "happy", "laughing",
    "angry", "sad", "scared", "suspicious", "confused", "curious",
    "proud", "shy", "unimpressed", "sleepy", "playful", "celebrate",
    // Expansion-pack expressions (amoureux/bahi/furieux/…).
    "inlove", "amazed", "furious", "disgusted", "sly", "dreamy",
    "sick", "panicked", "zen", "dazzled", "mocking", "determined",
];

/// Avatar accessories, in the same order
/// the frontend uses. A variant may carry one as a third segment:
/// `<shape>.<face>.<accessory>`. Variants stored before accessories
/// existed have no third segment and render bare — nothing rewrites
/// them.
pub const AVATAR_ACCESSORIES: &[&str] = &[
    "none", "cap", "crown", "party", "bow",
    "headphones", "halo", "antenna", "glasses", "shades",
];

/// Normalize a user-supplied avatar color: `None`/empty → `None`;
/// accepts `#rgb` / `#rrggbb` hex (case-insensitive), returns lowercase
/// `#rrggbb`; anything else → `Err`.
pub fn normalize_avatar_color(raw: Option<&str>) -> Result<Option<String>, String> {
    match raw.map(str::trim) {
        None | Some("") => Ok(None),
        Some(v) => {
            let hex = v.strip_prefix('#').unwrap_or(v);
            let valid = (hex.len() == 3 || hex.len() == 6)
                && hex.chars().all(|c| c.is_ascii_hexdigit());
            if !valid {
                return Err(format!("invalid avatar_color '{v}'; expected #rrggbb"));
            }
            let full = if hex.len() == 3 {
                hex.chars().flat_map(|c| [c, c]).collect::<String>()
            } else {
                hex.to_string()
            };
            Ok(Some(format!("#{full}").to_lowercase()))
        }
    }
}

/// Rogue character ids (the 30-character cast the desktop renders;
/// keep in sync with dias-desktop's rogue/characters.ts). A new
/// bot pins its character id as the variant.
pub const AVATAR_CHARACTERS: &[&str] = &[
    "daruma-do", "daruma-cham", "daruma-cam", "daruma-bac-ha",
    "daruma-hong-dau", "daruma-vang", "daruma-tim", "daruma-xanh-duong",
    "daruma-nau-gau", "daruma-trang-kinh", "daruma-den-meo", "daruma-xanh-la",
    "daruma-ngoc", "daruma-hong-phan", "daruma-socola", "daruma-xam",
    "daruma-chanh", "daruma-tim-dam", "daruma-bien-sau", "daruma-ruou",
    "daruma-tho", "daruma-vang-den", "daruma-mint-dam", "daruma-dat",
    "thach-sao-dao", "thach-sao-bac-ha", "be-cut", "thach-jelly",
    "nam-lun", "banh-bao",
];

/// Normalize a user-supplied avatar variant: `None`/empty → `None`
/// (hash-derived); a Rogue character id or a legacy
/// `<shape>[.<face>[.<accessory>]]` look; unknown → `Err`.
pub fn normalize_avatar_variant(raw: Option<&str>) -> Result<Option<String>, String> {
    match raw.map(str::trim) {
        None | Some("") => Ok(None),
        Some(v) => {
            let lower = v.to_lowercase();
            if AVATAR_CHARACTERS.contains(&lower.as_str()) {
                return Ok(Some(lower));
            }
            let mut parts = lower.split('.');
            let shape = parts.next().unwrap_or("");
            let face = parts.next();
            let accessory = parts.next();
            let extra = parts.next();
            if extra.is_some()
                || !AVATAR_VARIANTS.contains(&shape)
                || face.is_some_and(|f| !AVATAR_FACES.contains(&f))
                || accessory.is_some_and(|a| !AVATAR_ACCESSORIES.contains(&a))
            {
                return Err(format!(
                    "unknown avatar_variant '{v}'; expected '<shape>', '<shape>.<face>' or \
                     '<shape>.<face>.<accessory>' with shape one of: {} and face one of: {} \
                     and accessory one of: {}",
                    AVATAR_VARIANTS.join(", "),
                    AVATAR_FACES.join(", "),
                    AVATAR_ACCESSORIES.join(", ")
                ));
            }
            Ok(Some(lower))
        }
    }
}

/// Input for `POST /api/bots`.
#[derive(Clone, Debug)]
pub struct NewBot {
    pub name: String,
    pub description: String,
    pub system_prompt: String,
    pub avatar_emoji: String,
    pub avatar_variant: Option<String>,
    pub avatar_color: Option<String>,
    pub allowed_tools: Option<Vec<String>>,
    pub denied_tools: Option<Vec<String>>,
    pub channel_bindings: Option<Vec<String>>,
    pub skill_names: Vec<String>,
    pub provider_id: Option<String>,
    pub model: Option<String>,
    /// Template key to stamp on the minted bot (see [`Bot::template_key`]).
    /// Only the template "use" flow sets this; direct creation passes `None`.
    pub template_key: Option<String>,
}

/// Group row — the exact `GET /api/groups` item shape.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Group {
    pub channel: String,
    pub group_id: String,
    pub name: String,
    pub settings: Value,
    pub message_count: i64,
    pub member_count: i64,
    pub policy: Value,
    pub created_at: String,
    pub last_active: String,
}

/// Bot group: a multi-bot chat room. Bots in a group can exchange messages
/// with each other through `POST /api/bot-groups/{id}/message`, each reply
/// generated by a real harness turn — never faked.
///
/// `chief_bot_id` is the Chief-of-Staff: the bot that triages incoming user
/// messages and delegates to specialists. `None` means "first member".
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BotGroup {
    pub id: String,
    pub name: String,
    pub bot_ids: Vec<String>,
    #[serde(default)]
    pub chief_bot_id: Option<String>,
    /// Unix epoch seconds.
    pub created_at: i64,
    /// Last persisted message of the group, embedded by the list/detail
    /// reads so list UIs never fetch full history just for a preview
    /// (preview-design §2). `None` when the group has no messages.
    /// Always serialized (never skipped) on GET list/detail so clients
    /// can distinguish "computed, empty" (`null`) from "field absent"
    /// (pre-feature backend).
    #[serde(default)]
    pub last_message: Option<BotGroupLastMessage>,
    /// Hidden from the sidebar (group sunset: groups are read-only
    /// history now; the owner can hide one from the roster list
    /// without deleting its data). Absent from the serialized shape
    /// when `false`, so pre-sunset payloads stay byte-identical.
    #[serde(default, skip_serializing_if = "is_false")]
    pub hidden: bool,
}

/// Last persisted message of a bot group, embedded in the group object
/// by the list/detail reads so list UIs never fetch full history just
/// for a preview. Field order/names mirror `BotGroupMessage` minus
/// `group_id` (implied) and `reactions` (never needed for a preview).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotGroupLastMessage {
    pub id: String,
    pub bot_id: String,
    pub bot_name: String,
    pub text: String,
    /// Unix epoch seconds (same unit as `BotGroupMessage.created_at`).
    pub created_at: i64,
}

/// One step of a bot's plan snapshot, persisted with the message the turn
/// produced (persist-design §1.1/§2.3a). Same shape as `tools::plan::PlanStep`
/// and as `crate::storage::GroupPlanStep` (defined by the persist-sqlite
/// slice in `storage/bot_groups.rs`); defined here so the server layer does
/// not depend on the tools layer. `status` is locked to the `update_plan`
/// enum — `pending` | `in_progress` | `blocked` | `done` — and normalized
/// on the way in and out (unknown values coerce to `pending`, mirroring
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
/// This is the server-trait twin of `crate::storage::GroupMessageMeta`
/// (persist-sqlite slice, `storage/bot_groups.rs`): identical field
/// names, types, serde rules and normalization, so the two unify into a
/// single type at integration.
///
/// Serialization follows the §1.2 omit-when-empty rule: an empty meta
/// serializes to `{}`, so a message without a trace stays byte-identical
/// to the pre-trace shape.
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

/// Coerce a plan-step status to the locked `update_plan` enum
/// (persist-design §1.1): anything outside
/// `pending | in_progress | blocked | done` becomes `pending` — the same
/// coercion `tools::plan::normalize_steps` (and the storage twin) applies.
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
    /// so what lands in storage always matches the contract. Mirrors
    /// `crate::storage::GroupMessageMeta::normalized` exactly.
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

/// One persisted message in a bot group's log: either an incoming message
/// (from a member bot, or from the user when `bot_id` is empty) or a bot's
/// harness-generated reply.
///
/// The last five fields are the flat persisted turn trace
/// (persist-design §1.1/§1.2): all optional, omitted from the JSON when
/// empty/false, so a trace-free message serializes byte-identically to
/// the pre-trace shape. They mirror [`GroupMessageMeta`] field-for-field.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BotGroupMessage {
    pub id: String,
    pub group_id: String,
    pub bot_id: String,
    pub bot_name: String,
    pub text: String,
    /// Unix epoch seconds.
    pub created_at: i64,
    /// Emoji reactions on this message (single-user: `reacted` is whether
    /// the user added it). Defaults to empty for old rows.
    #[serde(default)]
    pub reactions: Vec<MessageReaction>,
    /// Final plan snapshot of the turn that produced this message.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plan: Vec<GroupPlanStep>,
    /// Reasoning tail of the turn; absent when empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thought: Option<String>,
    /// Pre-tool narration segments of the turn; absent when empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub narration: Option<String>,
    /// `true` only on the chief's synthesis reply; absent (= false) else.
    #[serde(default, skip_serializing_if = "is_false")]
    pub synthesis: bool,
    /// The `bot_dms` row id; only on `__dm__` handoff marker messages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dm_id: Option<String>,
    /// The message this one replies to (threading), when threaded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to_id: Option<String>,
}

impl BotGroupMessage {
    /// The message's persisted turn trace as a [`GroupMessageMeta`]
    /// (normalized: statuses coerced, blank strings dropped).
    pub fn meta(&self) -> GroupMessageMeta {
        GroupMessageMeta {
            plan: self.plan.clone(),
            thought: self.thought.clone(),
            narration: self.narration.clone(),
            synthesis: self.synthesis,
            dm_id: self.dm_id.clone(),
            reply_to_id: self.reply_to_id.clone(),
        }
        .normalized()
    }

    /// Replace the message's trace fields with `meta` (normalized at the
    /// boundary, §1.2). Used by both storage backends when constructing /
    /// returning a message so the flat fields and the meta never drift.
    pub fn apply_meta(&mut self, meta: &GroupMessageMeta) {
        let meta = meta.normalized();
        self.plan = meta.plan;
        self.thought = meta.thought;
        self.narration = meta.narration;
        self.synthesis = meta.synthesis;
        self.dm_id = meta.dm_id;
        self.reply_to_id = meta.reply_to_id;
    }
}

/// One emoji reaction aggregate on a group message.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MessageReaction {
    pub emoji: String,
    pub count: u32,
    /// Whether the current user added this reaction (toggle state).
    pub reacted: bool,
}

/// Chat session summary — the exact `GET /api/sessions` item shape.
/// Timestamps use the same `YYYY-MM-DDTHH:MM:SS` shape as the rest of the
/// API surface (bots, groups). `message_count` is the real row count from
/// the `messages` table (0 until the turn loop persists messages).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SessionSummary {
    pub id: String,
    pub title: String,
    pub created_at: String,
    pub updated_at: String,
    pub message_count: u64,
}

/// One persisted chat message — the `GET /api/sessions/{id}/messages` item shape.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionMessage {
    pub id: i64,
    pub role: String,
    pub content: String,
    pub created_at: i64,
}

/// Installed plugin metadata for marketplace catalog items.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PluginMeta {
    pub name: String,
    pub description: String,
    pub icon: Option<String>,
    pub version: String,
    pub author: String,
    pub enabled: bool,
}

/// Storage failure. `NotFound` → 404, `Invalid` → 400, `Internal` → 500 —
/// mirroring how the Python handlers map `{"error": ...}` dicts.
#[derive(Clone, Debug)]
pub enum StorageError {
    NotFound(String),
    Invalid(String),
    Internal(String),
}

/// Marketplace failure carrying the HTTP status the route should return
/// (Python: `MarketplaceError.status`).
#[derive(Clone, Debug)]
pub struct MarketplaceError {
    pub message: String,
    pub status: u16,
}

impl MarketplaceError {
    pub fn new(message: impl Into<String>, status: u16) -> Self {
        Self { message: message.into(), status }
    }
}

/// Persistent state for bots, groups and marketplace enablement
/// (Python: `GroupManager` + `BotManager` + marketplace state file).
pub trait Storage: Send + Sync {
    // -- bots --
    fn list_bots(&self) -> Vec<Bot>;
    fn create_bot(&self, input: NewBot) -> Result<Bot, StorageError>;
    fn get_bot(&self, id: &str) -> Option<Bot>;
    fn update_bot(&self, id: &str, patch: &Map<String, Value>) -> Result<Bot, StorageError>;
    fn delete_bot(&self, id: &str) -> bool;
    /// Marks a bot active (available). Never deactivates others — all bots
    /// stay online. Bot selection is client-side.
    fn set_active_bot(&self, id: &str) -> bool;
    fn active_bot(&self) -> Option<Bot>;

    // -- groups --
    fn list_groups(&self) -> Vec<Group>;
    fn get_group(&self, channel: &str, group_id: &str) -> Option<Group>;
    fn set_group_muted(&self, channel: &str, group_id: &str, muted: bool) -> Result<(), StorageError>;
    fn set_group_policy(&self, channel: &str, group_id: &str, policy: &Value) -> Result<Value, StorageError>;

    // -- bot groups (multi-bot chat rooms) --
    /// Create a bot group. `Invalid` when the name is blank, `NotFound`
    /// when any bot id is unknown.
    fn create_bot_group(&self, name: &str, bot_ids: Vec<String>) -> Result<BotGroup, StorageError>;
    /// All bot groups, oldest first.
    fn list_bot_groups(&self) -> Vec<BotGroup>;
    fn get_bot_group(&self, id: &str) -> Option<BotGroup>;
    /// Delete a group and all its messages. `false` when the id is unknown.
    fn delete_bot_group(&self, id: &str) -> bool;
    /// Delete all messages (and their reactions) of a group, keeping the
    /// group itself. `false` when the id is unknown.
    fn clear_bot_group_messages(&self, id: &str) -> bool;
    /// Add a bot to a group (idempotent). `NotFound` for an unknown group
    /// or an unknown bot id.
    fn add_bot_to_group(&self, group_id: &str, bot_id: &str) -> Result<BotGroup, StorageError>;
    /// Remove a bot from a group. `NotFound` for an unknown group, or when
    /// the bot is not a member of it.
    fn remove_bot_from_group(&self, group_id: &str, bot_id: &str) -> Result<BotGroup, StorageError>;
    /// Designate the Chief-of-Staff bot for a group. `NotFound` for an
    /// unknown group or when the bot is not a member.
    fn set_group_chief(&self, group_id: &str, bot_id: &str) -> Result<BotGroup, StorageError>;
    /// Set a group's sidebar-hidden flag (group sunset). `NotFound`
    /// for an unknown group.
    fn set_bot_group_hidden(&self, group_id: &str, hidden: bool) -> Result<BotGroup, StorageError>;
    /// Persist one message in a group's log, together with its persisted
    /// turn trace (`meta`, persist-design §2.3a; pass
    /// `&GroupMessageMeta::default()` for trace-free messages).
    /// `NotFound` for an unknown group.
    fn add_bot_group_message(
        &self,
        group_id: &str,
        bot_id: &str,
        bot_name: &str,
        text: &str,
        meta: &GroupMessageMeta,
    ) -> Result<BotGroupMessage, StorageError>;
    /// All messages in a group, oldest first. Empty for unknown groups.
    fn list_bot_group_messages(&self, group_id: &str) -> Vec<BotGroupMessage>;
    /// Toggle an emoji reaction on a group message (single-user: adds the
    /// reaction if absent, removes it if present). Returns the message's
    /// updated reaction list. `NotFound` for an unknown message.
    fn toggle_group_message_reaction(
        &self,
        message_id: &str,
        emoji: &str,
    ) -> Result<Vec<MessageReaction>, StorageError>;
    /// Persist a bot-to-bot DM (status starts as `pending`).
    /// `group_id` is `None` for global DMs.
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
    ) -> Result<crate::groups::dm::BotDM, StorageError>;
    /// Persist the refusal record of a cold DM the send-side secret
    /// shield blocked: a global DM row with status `blocked`, EMPTY
    /// task/context (the blocked text is never stored), the shield's
    /// store-class label (`block_class`) and the cold-initiation
    /// origin (`block_origin`: `direct` | `routine`) as its only
    /// reason metadata. The row counts toward the cold-DM daily caps
    /// like any other initiation (see
    /// [`Self::count_cold_dm_initiations`]).
    #[allow(clippy::too_many_arguments)]
    fn create_blocked_bot_dm(
        &self,
        from_bot_id: &str,
        from_bot_name: &str,
        to_bot_id: &str,
        to_bot_name: &str,
        depth: u8,
        block_class: &str,
        block_origin: &str,
    ) -> Result<crate::groups::dm::BotDM, StorageError>;
    /// Mark a DM resolved (`replied` | `timeout` | `failed`).
    fn resolve_bot_dm(
        &self,
        dm_id: &str,
        reply: Option<&str>,
        status: crate::groups::dm::DmStatus,
    ) -> Result<bool, StorageError>;
    /// Record the recipient's assignment acknowledgement on a DM
    /// row, first-writer-wins (see
    /// `BotGroupStore::try_record_dm_ack`): `true` only for the one
    /// call that recorded it. Default no-op for backends without
    /// persisted DMs.
    fn record_bot_dm_ack(
        &self,
        _dm_id: &str,
        _ack_text: &str,
        _ack_at: i64,
    ) -> Result<bool, StorageError> {
        Ok(false)
    }
    /// Rewrite the text of a group's `__dm__` transcript marker for
    /// one DM (group-parity BITE 4: enrich the marker in place with
    /// the completed exchange's result). `false` when no such marker
    /// exists. Default no-op for backends without persisted group
    /// messages.
    fn update_dm_marker_text(
        &self,
        _group_id: &str,
        _dm_id: &str,
        _text: &str,
    ) -> Result<bool, StorageError> {
        Ok(false)
    }
    /// All DMs in a group, oldest first. Empty for unknown groups.
    fn list_bot_dms(&self, group_id: &str) -> Vec<crate::groups::dm::BotDM>;
    /// All global DMs (`group_id IS NULL`), oldest first — the DM inbox.
    fn list_global_dms(&self) -> Vec<crate::groups::dm::BotDM> {
        Vec::new()
    }
    /// How many cold-DM initiations `from_bot_id` has started since
    /// `since_epoch` (UTC day start, by the caller), optionally only
    /// those addressed to `to_bot_id`. An initiation is a global DM
    /// row at depth 1 — both cold DMs proper and DMs a group turn
    /// opened toward an out-of-group bot count; group-internal DMs
    /// never do (they carry a `group_id`). `blocked` refusal rows
    /// count too: a shield-blocked attempt still spends budget, so
    /// recording the refusal opens no way around the caps. Default
    /// counts from [`Self::list_global_dms`]; backends may override
    /// with a query.
    fn count_cold_dm_initiations(
        &self,
        from_bot_id: &str,
        to_bot_id: Option<&str>,
        since_epoch: i64,
    ) -> i64 {
        self.list_global_dms()
            .iter()
            .filter(|dm| {
                dm.depth == 1
                    && dm.from_bot_id == from_bot_id
                    && dm.created_at >= since_epoch
                    && to_bot_id.map_or(true, |t| dm.to_bot_id == t)
            })
            .count() as i64
    }
    /// Admin kill switch: "Messaging Between Bots".
    ///
    /// Default ON. When OFF, the `dm_bot` tool is disabled and bots cannot
    /// DM each other. Backed by the `settings.messaging_between_bots` kv
    /// key (`"1"`/`"0"`).
    fn messaging_between_bots(&self) -> bool {
        true
    }
    /// Persist the kill-switch value. Default no-op (memory backends that
    /// don't persist settings keep the in-memory field instead).
    fn set_messaging_between_bots(&self, _enabled: bool) -> Result<(), StorageError> {
        Ok(())
    }
    /// The roster's Primary Bot: the id of the one bot the owner
    /// designated as the team's main point of contact, or `None`
    /// when no bot is designated (the feature is then fully off and
    /// every bot behaves exactly as before). Backed by the
    /// `roster.primary_bot_id` kv key. Read at the top of every 1:1
    /// turn, so a designation change takes effect on the next turn.
    /// The id is NOT validated here — a hand-edited DB may name a
    /// deleted bot; readers resolve defensively (unknown id = no
    /// primary), and `delete_bot` clears the key when the
    /// designated bot is deleted.
    fn primary_bot_id(&self) -> Option<String> {
        None
    }
    /// Designate (`Some`) or clear (`None`) the Primary Bot.
    /// Owner-API only — no bot tool may call this (mirrors
    /// `initiative_enabled` / `sender_allowlist`). Default no-op for
    /// backends that don't persist settings.
    fn set_primary_bot_id(&self, _id: Option<&str>) -> Result<(), StorageError> {
        Ok(())
    }
    /// Boot reconciliation for bot-to-bot DMs: rows still `pending`
    /// older than `max_age_secs` (the recipient leash) are resolved
    /// to `timeout` — their detached executor task died with the
    /// previous process, so no one will ever resolve them, and a
    /// permanently-pending row is invisible to the sender's DM
    /// results block (only terminal outcomes ride it). Returns how
    /// many rows were resolved. Default: no rows (backends without
    /// persisted DMs).
    fn reconcile_stale_pending_dms(&self, _now: i64, _max_age_secs: i64) -> usize {
        0
    }
    /// Sidebar drag-and-drop order: `"<kind>:<id>"` entries (`"bot:…"` /
    /// `"group:…"`), top to bottom. Backed by the `ui.sidebar_order` kv key
    /// (JSON array). Empty = default order (groups first, then bots).
    fn sidebar_order(&self) -> Vec<String> {
        Vec::new()
    }
    /// Persist the sidebar order. Entries that don't match `<kind>:<id>`
    /// are dropped by the route handler, never stored.
    fn set_sidebar_order(&self, _order: Vec<String>) -> Result<(), StorageError> {
        Ok(())
    }
    /// Sidebar pins: `"bot:<id>"` entries, in pin order — the pinned
    /// bots float to the top of the sidebar's one list. Backed by the
    /// `ui.sidebar_pins` kv key (JSON array). Empty = nothing pinned.
    fn sidebar_pins(&self) -> Vec<String> {
        Vec::new()
    }
    /// Persist the sidebar pins. Malformed entries are dropped by
    /// the route handler, never stored.
    fn set_sidebar_pins(&self, _pins: Vec<String>) -> Result<(), StorageError> {
        Ok(())
    }
    /// The USER's own stated location/address (kv key
    /// `settings.user_location`), or `None` when they have never
    /// stated one. User-level: the same value for every bot — it is
    /// about the user, not about a bot. Injected into every turn by
    /// `resolve_bot_context` so "nearest …" requests have an anchor.
    fn user_location(&self) -> Option<String> {
        None
    }
    /// Persist (or, with `None`, clear) the user's location. Default
    /// no-op for backends that don't persist settings.
    fn set_user_location(&self, _location: Option<&str>) -> Result<(), StorageError> {
        Ok(())
    }
    /// The AUTO-detected user location record (kv key
    /// `settings.user_location_auto`, JSON — see
    /// [`crate::storage::UserLocationAuto`]), or `None` when no
    /// detection has ever produced one. Never replaces the
    /// user-stated location: stated always wins.
    fn user_location_auto(&self) -> Option<crate::storage::UserLocationAuto> {
        None
    }
    /// Persist (or, with `None`, clear) the auto-detected location
    /// record. Default no-op for backends that don't persist
    /// settings.
    fn set_user_location_auto(
        &self,
        _record: Option<&crate::storage::UserLocationAuto>,
    ) -> Result<(), StorageError> {
        Ok(())
    }
    /// Whether automatic location detection is enabled (kv key
    /// `settings.user_location_auto_enabled`, `"1"`/`"0"`). ABSENT =
    /// enabled: detection is on unless the user turned it off.
    fn user_location_auto_enabled(&self) -> bool {
        true
    }
    /// Persist the auto-detection on/off flag. Default no-op for
    /// backends that don't persist settings.
    fn set_user_location_auto_enabled(&self, _enabled: bool) -> Result<(), StorageError> {
        Ok(())
    }
    /// The raw stored attention-economy config (kv key
    /// `settings.attention_economy`, JSON — see
    /// `server::attention`), or `None` when the owner has never
    /// set one. Raw string, parsed by the attention module, so a
    /// corrupt value surfaces to the caller as unusable rather
    /// than being silently swallowed here. Default `None`
    /// (backends that don't persist settings serve the defaults).
    fn attention_config_raw(&self) -> Option<String> {
        None
    }
    /// Persist (or, with `None`, clear) the raw attention-economy
    /// config. Default no-op for backends that don't persist
    /// settings.
    fn set_attention_config_raw(&self, _raw: Option<&str>) -> Result<(), StorageError> {
        Ok(())
    }
    /// The raw stored Initiative-lite config (kv key
    /// `settings.initiative`, JSON — see `server::initiative`), or
    /// `None` when the owner has never set one. Raw string, parsed
    /// by the initiative module, mirroring `attention_config_raw`.
    /// Default `None` (backends that don't persist settings serve
    /// the defaults).
    fn initiative_config_raw(&self) -> Option<String> {
        None
    }
    /// Persist (or, with `None`, clear) the raw Initiative-lite
    /// config. Default no-op for backends that don't persist
    /// settings.
    fn set_initiative_config_raw(&self, _raw: Option<&str>) -> Result<(), StorageError> {
        Ok(())
    }
    /// The raw stored Proactive Messages config (kv key
    /// `settings.proactive`, JSON — see `server::proactive`), or
    /// `None` when the owner has never set one. Raw string, parsed
    /// by the proactive module, mirroring `initiative_config_raw`.
    /// Default `None` (backends that don't persist settings serve
    /// the defaults).
    fn proactive_config_raw(&self) -> Option<String> {
        None
    }
    /// Persist (or, with `None`, clear) the raw Proactive Messages
    /// config. Default no-op for backends that don't persist
    /// settings.
    fn set_proactive_config_raw(&self, _raw: Option<&str>) -> Result<(), StorageError> {
        Ok(())
    }

    // -- sessions --
    /// List chat sessions, most recently active first. Rows are created
    /// when a chat turn runs (see [`touch_session`](Storage::touch_session)),
    /// so this is the real conversation list, never invented.
    fn list_sessions(&self) -> Vec<SessionSummary>;
    /// Create the session row if it does not exist yet, otherwise bump its
    /// `updated_at`. Idempotent; best-effort — a storage failure must never
    /// break the chat request that triggered it.
    fn touch_session(&self, session_id: &str);
    /// Append one message to a session's history. Best-effort: failures are
    /// logged, never surfaced — chat must work even if history can't persist.
    /// `role` is `"user"`, `"assistant"`, or `"system"`.
    fn append_session_message(&self, session_id: &str, role: &str, content: &str);
    /// List a session's messages in insertion order. Returns empty on any
    /// storage failure. Session IDs are namespaced per bot
    /// (`botmsg_<bot_id>`, `botmsg_<group>_<bot>`, `botchat_<bot_id>_…`),
    /// so a bot can never read another bot's history through this method.
    fn list_session_messages(&self, session_id: &str) -> Vec<SessionMessage>;
    fn prompt_messages(&self, session_id: &str, _limit: usize, _epoch: usize) -> Vec<SessionMessage> {
        self.list_session_messages(session_id)
    }
    /// Atomically claim the history stored under `from_session_id`
    /// for `to_session_id` (session-scoping migration): moves it
    /// only when the target has no messages and the source has
    /// some; returns whether the move happened. Exactly one claim
    /// can win a given source — racing claims by other bots leave
    /// them with empty histories rather than copies. Default:
    /// no move (backends that do not persist sessions).
    fn claim_session_messages(&self, _from_session_id: &str, _to_session_id: &str) -> bool {
        false
    }
    /// Delete all messages in a session (used by `/clear` with persistence).
    /// Best-effort.
    fn clear_session_messages(&self, session_id: &str);
    /// Auto-compact watermark: id of the newest message the last
    /// compaction attempt covered for this session, or `None` when the
    /// session was never compacted. Message ids are AUTOINCREMENT, so
    /// the watermark stays meaningful after a compaction clears and
    /// rewrites the history. Backed by the
    /// `sessions.autocompact_watermark.<id>` kv key. Default `None`
    /// (backends that do not persist it simply re-derive due-ness from
    /// the history size alone).
    fn compact_watermark(&self, _session_id: &str) -> Option<i64> {
        None
    }
    /// Persist the auto-compact watermark. Default no-op.
    fn set_compact_watermark(
        &self,
        _session_id: &str,
        _message_id: i64,
    ) -> Result<(), StorageError> {
        Ok(())
    }

    // -- channel auto-reply runner state --
    /// Inbound message ids the channel auto-reply runner has already
    /// claimed for one channel (oldest first, capped by the runner).
    /// Backed by the `channels.runner_seen.<channel>` kv key (JSON
    /// array). Claiming an id BEFORE dispatch is what makes a crash
    /// mid-turn safe: the message is never answered twice. Default:
    /// empty (backends that do not persist it re-derive nothing — the
    /// runner then relies on its in-memory cursor alone).
    fn channel_seen_ids(&self, _channel: &str) -> Vec<String> {
        Vec::new()
    }
    /// Replace one channel's seen-id list. Default no-op.
    fn set_channel_seen_ids(
        &self,
        _channel: &str,
        _ids: Vec<String>,
    ) -> Result<(), StorageError> {
        Ok(())
    }
    /// Atomically claim one inbound message id for a channel
    /// (A2-W2-01): returns `true` when the id is NEWLY claimed by this
    /// call, `false` when it was already claimed. This replaces the
    /// runner's old get→check→push→set sequence, whose separate lock
    /// acquisitions let two parallel chats on the same channel erase
    /// each other's claim.
    ///
    /// The default body is the naive get/push/set (fine for stub
    /// backends, whose seen/set pair is only raced in the same way the
    /// old runner code was); persistent backends override it with a
    /// single-lock read-modify-write. The stored shape is unchanged:
    /// the same JSON array, oldest first, capped at the newest 5000
    /// ids (the channel runner's `MAX_SEEN_IDS`).
    fn claim_channel_seen_id(&self, channel: &str, id: &str) -> bool {
        /// Mirror of `channel_runner::MAX_SEEN_IDS` (the runner owns
        /// the constant; this layer must not depend on it).
        const MAX_SEEN_IDS: usize = 5000;
        let mut ids = self.channel_seen_ids(channel);
        if ids.iter().any(|x| x == id) {
            return false;
        }
        ids.push(id.to_string());
        if ids.len() > MAX_SEEN_IDS {
            let excess = ids.len() - MAX_SEEN_IDS;
            ids.drain(..excess);
        }
        let _ = self.set_channel_seen_ids(channel, ids);
        true
    }
    /// Auto-reply pause deadline (epoch seconds) for one channel chat,
    /// set when the account owner takes over the conversation (human
    /// handoff). Backed by the `channels.runner_pause.<channel>.<chat>`
    /// kv key. Default `None` (never paused).
    fn channel_pause_until(&self, _channel: &str, _chat_id: &str) -> Option<i64> {
        None
    }
    /// Persist the pause deadline for one channel chat. Default no-op.
    fn set_channel_pause_until(
        &self,
        _channel: &str,
        _chat_id: &str,
        _until: i64,
    ) -> Result<(), StorageError> {
        Ok(())
    }
    /// Persisted poll cursor for one channel chat: the newest
    /// platform message id the runner has fully processed there
    /// (Discord REST polling resumes with `?after=<cursor>`, so a
    /// restart never re-delivers old messages). Backed by the
    /// `channels.runner_cursor.<channel>.<chat_id>` kv key. Default
    /// `None` (never polled — the runner bootstraps the cursor at the
    /// newest existing message instead of answering history).
    fn channel_poll_cursor(&self, _channel: &str, _chat_id: &str) -> Option<String> {
        None
    }
    /// Persist the poll cursor for one channel chat. Default no-op.
    fn set_channel_poll_cursor(
        &self,
        _channel: &str,
        _chat_id: &str,
        _cursor: &str,
    ) -> Result<(), StorageError> {
        Ok(())
    }

    // -- marketplace --
    fn plugins(&self) -> Vec<PluginMeta>;
    fn enable_plugin(&self, name: &str) -> Result<(), StorageError>;
    /// Record (upsert) a plugin's metadata, e.g. after discovering it on
    /// disk. Overwrites any existing entry for the same name.
    fn install_plugin(&self, meta: &PluginMeta) -> Result<(), StorageError>;
    fn uninstall_plugin(&self, name: &str) -> bool;
    fn disabled_tools(&self) -> BTreeSet<String>;
    fn set_tool_disabled(&self, name: &str, disabled: bool);
}

// ---------------------------------------------------------------------------
// Updater, Zalo-personal
// ---------------------------------------------------------------------------

/// `GET /api/updates/check` shape (Python: `version.check_github_update()`).
#[derive(Clone, Debug, Serialize)]
pub struct UpdateInfo {
    pub has_update: bool,
    pub current_version: String,
    pub latest_version: String,
    pub download_url: String,
    pub release_notes: String,
    pub published_at: String,
}

/// Update checker (Python: `agent.src.version.check_github_update`).
/// `Err` → 502 `{"error": ...}`.
pub trait Updater: Send + Sync {
    fn check(&self) -> BoxFuture<'_, Result<UpdateInfo, String>>;
}

// ---------------------------------------------------------------------------
// Channels
// ---------------------------------------------------------------------------

/// Public status of one channel for `GET /api/channels`.
///
/// `status` is one of `connected`, `disconnected`, `not-configured` or
/// `connected` (credential verified live against the platform API),
/// `not-configured`, or `unsupported`. Channels the Rust core does not
/// implement report `unsupported` with an honest `detail` — never
/// "not wired".
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ChannelInfo {
    pub id: String,
    pub name: String,
    pub status: String,
    pub supported: bool,
    pub detail: Option<String>,
}

/// One inbound message from a channel platform, normalized across
/// Telegram / Discord / Messenger.
///
/// - `id`: platform update id (Telegram `update_id`, Discord message id,
///   Messenger `mid`).
/// - `chat_id`: Telegram chat id, Discord channel id, Messenger PSID.
/// - `ts`: ISO-8601 UTC timestamp when the platform provides one
///   (Discord); otherwise the platform epoch as a string (Telegram).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InboundMessage {
    pub id: String,
    pub chat_id: String,
    pub sender: Option<String>,
    pub text: String,
    pub ts: Option<String>,
    /// ISO 639-1 language code from the platform (e.g. Telegram's
    /// `from.language_code`). Used as fallback when the message text
    /// itself is too short/ambiguous to detect language.
    pub language_code: Option<String>,
    /// Platform file id of an attached photo (Telegram), present only
    /// between parsing and the adapter's download step — the polling
    /// adapter resolves it into `images` before returning, so API
    /// consumers never see it.
    #[serde(default, skip_serializing)]
    pub image_file_id: Option<String>,
    /// True when the platform payload itself states the author is a
    /// bot — wired only by the adapters whose parse already reads
    /// such a flag from the same object (Telegram `from.is_bot`,
    /// Discord `author.bot` on both transports, Slack sender
    /// `bot_id` presence via `actor_for`); every other adapter
    /// leaves it false (IDEA 2 review F3). Feeds admission's
    /// `sender_kind`: a
    /// flagged sender classifies as a BOT sender (never admitted
    /// via an allowlist), not merely the account's own self-echo.
    #[serde(default)]
    pub sender_is_bot: bool,
    /// Attached images the adapter already downloaded (the same shape
    /// chat turns consume). Empty for text-only messages.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<crate::harness::types::MessageImage>,
}

/// Info returned by a successful `POST /api/channels/:id/connect`.
#[derive(Clone, Debug, Serialize)]
pub struct ChannelConnectInfo {
    pub bot_username: Option<String>,
    pub message: String,
}

/// Auto-reply binding for one channel: the owner opted in by adding
/// `"auto_reply": true` and `"bot_id": "<id>"` to the channel's config
/// file (`$DIAS_HOME/channels/<id>.json`). The channel runner polls the
/// channel and drives turns as this bot.
#[derive(Clone, Debug)]
pub struct AutoReplyBinding {
    /// The bot that answers inbound messages on this channel.
    pub bot_id: String,
    /// The channel account's own sender label (the stored
    /// `bot_username`), so the runner can recognize messages sent by
    /// the account itself (self-echo / human handoff signal).
    pub own_sender: Option<String>,
    /// Discord text-channel ids the runner polls for inbound
    /// messages (from `"poll_channel_ids"` in the channel config;
    /// Discord has no "all channels" ingress). Empty for every other
    /// channel — and for a Discord binding without the field, which
    /// the runner skips (it cannot poll without channel ids).
    pub poll_channel_ids: Vec<String>,
    /// Per-binding sender allowlist (IDEA 2 admission); empty = not
    /// enforced. See `StoredChannel.sender_allowlist`.
    pub sender_allowlist: Vec<super::admission::AllowedSender>,
}

/// The raw auto-reply binding stored on one channel, as shown and
/// edited by the settings UI: which bot answers (if any) and whether
/// the runner is opted in. Unlike [`AutoReplyBinding`] (the runner's
/// effective view), this reflects the stored values even when the
/// pair is incomplete — e.g. a bot chosen but auto-reply still off.
#[derive(Clone, Debug, Default, Serialize)]
pub struct ChannelBinding {
    /// Bot bound to this channel (`None` = unbound).
    pub bot_id: Option<String>,
    /// Auto-reply runner opt-in flag as stored.
    pub auto_reply: bool,
    /// Per-binding sender allowlist as stored (IDEA 2 admission);
    /// empty = not enforced.
    #[serde(default)]
    pub sender_allowlist: Vec<super::admission::AllowedSender>,
}

/// The stored risk acknowledgement for one channel (BBP P2): the
/// owner has explicitly accepted the risks of an unofficial
/// (personal-account) channel. Only `whatsapp-personal` consumes
/// this in v1 — its bridge handle is registered (and the bridge is
/// told `account.ack_risk`) only while this is acknowledged — but
/// the value is stored generically for any channel.
#[derive(Clone, Debug, Default, Serialize)]
pub struct RiskAck {
    /// Whether the risk is currently acknowledged.
    pub acknowledged: bool,
    /// When the acknowledgement was recorded (ISO timestamp), when
    /// it is in effect.
    pub acknowledged_at: Option<String>,
}

/// Channel failure carrying the HTTP status the route should return.
#[derive(Clone, Debug)]
pub struct ChannelError {
    pub status: u16,
    pub message: String,
}
impl ChannelError {
    pub fn new(status: u16, message: impl Into<String>) -> Self {
        Self { status, message: message.into() }
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(400, message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(404, message)
    }

    /// Upstream (platform API) failure.
    pub fn upstream(message: impl Into<String>) -> Self {
        Self::new(502, message)
    }
}

/// Facebook App credentials for the Messenger OAuth login flow.
/// Persisted at `$DIAS_HOME/channels/messenger_oauth.json` (0600); the
/// secret is never returned by any API.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct MessengerOAuthConfig {
    #[serde(default)]
    pub app_id: String,
    #[serde(default)]
    pub app_secret: String,
}

impl std::fmt::Debug for MessengerOAuthConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MessengerOAuthConfig")
            .field("app_id", &self.app_id)
            .field("app_secret", &"<redacted>")
            .finish()
    }
}

/// Channel registry (Rust-native port of Python's `gateway/channel.py`
/// adapters + `KNOWN_CHANNELS`). Telegram, Discord and Messenger are
/// implemented for real against their platform APIs; every other platform
/// reports `unsupported` honestly.
///
/// Secrets live only in the per-channel 0600 config files; they are never
/// returned by `info` and never appear in error messages or logs.
pub trait ChannelRegistry: Send + Sync {
    /// Fixed channel list (mirrors [`KNOWN_CHANNELS`] order).
    fn channel_ids(&self) -> Vec<String>;
    /// Current public status of one channel. Unknown ids report
    /// `unsupported` with `detail` "unknown channel".
    fn info(&self, id: &str) -> ChannelInfo;
    /// Save the credential after a live verification against the platform
    /// API. `Ok` only when the platform accepted the credential.
    fn connect(&self, id: &str, token: &str) -> BoxFuture<'_, Result<ChannelConnectInfo, ChannelError>>;
    /// Drop the stored credential. Idempotent: disconnecting an
    /// unconfigured channel succeeds.
    fn disconnect(&self, id: &str) -> Result<(), ChannelError>;
    /// Live self-test: with `chat_id` sends a test message, without it
    /// just re-verifies the stored credential. `Ok` carries a short
    /// human-readable confirmation.
    fn test(
        &self,
        id: &str,
        chat_id: Option<&str>,
        message: Option<&str>,
    ) -> BoxFuture<'_, Result<String, ChannelError>>;
    /// Poll for inbound messages (ingress).
    ///
    /// - Telegram: `getUpdates`; `after` is the last seen `update_id`
    ///   (exclusive). `chat_id` optionally filters to one chat.
    /// - Discord: recent channel messages; `chat_id` is the **channel id**
    ///   (required), `after` is the last seen message id (exclusive).
    /// - Messenger: has no polling API — returns 501 with webhook setup
    ///   guidance. See `docs/channels.md`.
    fn poll_updates(
        &self,
        id: &str,
        chat_id: Option<&str>,
        after: Option<&str>,
    ) -> BoxFuture<'_, Result<Vec<InboundMessage>, ChannelError>>;
    /// Saved Messenger OAuth app credentials, if the user configured them.
    fn messenger_oauth_config(&self) -> Option<MessengerOAuthConfig> {
        None
    }
    /// Save Messenger OAuth app credentials (0600). The secret is never
    /// echoed back.
    fn save_messenger_oauth_config(
        &self,
        app_id: &str,
        app_secret: &str,
    ) -> Result<(), ChannelError> {
        let _ = (app_id, app_secret);
        Err(ChannelError::bad_request(
            "messenger oauth is not supported by this registry",
        ))
    }
    /// Build the Facebook Login URL for Messenger connect. A single-use
    /// CSRF `state` is minted and must be echoed back to
    /// [`ChannelRegistry::messenger_oauth_callback`].
    fn messenger_oauth_start(&self, redirect_uri: &str) -> Result<String, ChannelError> {
        let _ = redirect_uri;
        Err(ChannelError::bad_request(
            "messenger oauth is not supported by this registry",
        ))
    }
    /// Finish the OAuth login: validate the single-use `state`, exchange
    /// `code` for a user token, take the first managed Page, verify its
    /// Page token and persist it as the messenger channel credential.
    /// `Ok` carries the connected Page's display name.
    fn messenger_oauth_callback(
        &self,
        code: &str,
        state: &str,
        redirect_uri: &str,
    ) -> BoxFuture<'_, Result<String, ChannelError>> {
        let _ = (code, state, redirect_uri);
        Box::pin(async {
            Err(ChannelError::bad_request(
                "messenger oauth is not supported by this registry",
            ))
        })
    }
    /// Push inbound webhook messages into the per-channel ingress queue.
    /// Called by webhook routes after verification. Default: no-op.
    fn push_webhook_messages(&self, id: &str, msgs: Vec<InboundMessage>) {
        let _ = (id, msgs);
    }
    /// Set the verify token used to validate inbound webhook requests
    /// (`hub.verify_token`). In-memory only. Default: no-op.
    fn set_webhook_verify_token(&self, id: &str, token: &str) {
        let _ = (id, token);
    }
    /// Get the configured webhook verify token for a channel, if any.
    fn webhook_verify_token(&self, id: &str) -> Option<String> {
        let _ = id;
        None
    }
    /// App secret used to verify HMAC signatures on inbound webhooks
    /// (`X-Hub-Signature-256` for Messenger/WhatsApp, `X-Line-Signature`
    /// for LINE, `X-ZEvent-Signature` for Zalo OA). The secret itself is
    /// never returned by any API.
    ///
    /// Returns `None` when the channel has no stored secret — webhook
    /// routes then log a warning and accept the payload (backward
    /// compatible with setups that never configured a secret), because
    /// rejecting would break existing working setups. Default: `None`.
    fn webhook_app_secret(&self, id: &str) -> Option<String> {
        let _ = id;
        None
    }
    /// The auto-reply binding for a channel, when the owner opted in
    /// (`"auto_reply": true` + `"bot_id"` in the channel config file).
    /// `None` → the channel behaves exactly as before (no background
    /// polling, no automatic replies). Default: `None`.
    fn auto_reply_binding(&self, _id: &str) -> Option<AutoReplyBinding> {
        None
    }
    /// The stored auto-reply binding for a channel, as the settings
    /// UI shows it (raw stored values, possibly incomplete). Default:
    /// unbound.
    fn binding(&self, _id: &str) -> ChannelBinding {
        ChannelBinding::default()
    }
    /// Replace a channel's stored auto-reply binding. Must preserve
    /// the channel's credential and every other stored field — a
    /// binding write never clobbers the connection. Default: unsupported.
    fn set_binding(
        &self,
        _id: &str,
        _bot_id: Option<&str>,
        _auto_reply: bool,
    ) -> Result<ChannelBinding, ChannelError> {
        Err(ChannelError::bad_request(
            "channel binding is not supported by this registry",
        ))
    }
    /// Replace a channel binding's sender allowlist (IDEA 2
    /// admission). Must preserve the channel's credential, binding
    /// and every other stored field. Unknown channel → 404 (same
    /// convention as `set_binding`). Default: unsupported.
    fn set_binding_allowlist(
        &self,
        _id: &str,
        _senders: Vec<super::admission::AllowedSender>,
    ) -> Result<ChannelBinding, ChannelError> {
        Err(ChannelError::bad_request(
            "channel sender allowlist is not supported by this registry",
        ))
    }
    /// The stored risk acknowledgement for a channel (BBP P2).
    /// Default: never acknowledged.
    fn risk_ack(&self, _id: &str) -> RiskAck {
        RiskAck::default()
    }
    /// Record (or revoke) a channel's risk acknowledgement. Must
    /// preserve the channel's credential and every other stored
    /// field — an ack write never clobbers the connection. Unknown
    /// channel → 404 (same convention as `set_binding`). Default:
    /// unsupported.
    fn set_risk_ack(
        &self,
        _id: &str,
        _acknowledged: bool,
    ) -> Result<RiskAck, ChannelError> {
        Err(ChannelError::bad_request(
            "channel risk acknowledgement is not supported by this registry",
        ))
    }
    /// Store one named secret in a channel's stored config
    /// (BBP P4, additive: Slack's app-level `xapp` token lands in
    /// `secrets["app_token"]` this way). Must preserve the
    /// channel's credential and every other stored field — a
    /// secret write never clobbers the connection. The value is
    /// never echoed back. Default: unsupported.
    fn set_channel_secret(
        &self,
        _id: &str,
        _key: &str,
        _value: &str,
    ) -> Result<(), ChannelError> {
        Err(ChannelError::bad_request(
            "channel secrets are not supported by this registry",
        ))
    }
    /// Read one named secret from a channel's stored config (the
    /// `secrets` map written by [`ChannelRegistry::set_channel_secret`]
    /// and by multi-value connects). The value is a credential:
    /// callers must never log or return it. Default: `None`.
    fn channel_secret(&self, _id: &str, _key: &str) -> Option<String> {
        None
    }
    /// Feishu connect (additive, Feishu-only): verify the
    /// App ID + App Secret pair LIVE against the platform, then
    /// persist — the App Secret as the stored token, the App ID and
    /// the webhook Verification Token / Encrypt Key as named secrets.
    /// A rejected credential is never saved. Default: unsupported.
    fn connect_feishu(
        &self,
        _app_id: &str,
        _app_secret: &str,
        _verification_token: Option<&str>,
        _encrypt_key: Option<&str>,
    ) -> BoxFuture<'_, Result<ChannelConnectInfo, ChannelError>> {
        Box::pin(async {
            Err(ChannelError::bad_request(
                "feishu connect is not supported by this registry",
            ))
        })
    }
    /// Stage a Feishu App ID as a stored secret WITHOUT connecting
    /// (unified-login partial state: the renderer submits one field
    /// at a time, so the App ID is stored first and the App Secret
    /// step verifies the pair). Staging never marks the channel
    /// connected. Default: unsupported.
    fn feishu_stage_app_id(&self, _app_id: &str) -> Result<(), ChannelError> {
        Err(ChannelError::bad_request(
            "feishu app_id staging is not supported by this registry",
        ))
    }
    /// Raw stored token for a channel (for operation dispatch by bot
    /// tools). `Err` when the channel is not connected.
    fn channel_token(&self, id: &str) -> Result<String, ChannelError> {
        let _ = id;
        Err(ChannelError::bad_request("not supported by this registry"))
    }
    /// API base override for a channel (used by bot tools).
    fn channel_api_base(&self, id: &str) -> String {
        let _ = id;
        String::new()
    }
}

/// `$DIAS_HOME`, else `~/.dias` (Python: `os.environ.get("DIAS_HOME", ...)`
/// in `agent/src/config.py`). Touches no files.
///
/// This is the ONE canonical data-directory function. The Tauri shell used
/// to compute it differently (`HOME` env first, then `USERPROFILE`), which
/// could point the app at a different folder than the backend — e.g. after
/// an update that ran under another user context — making saved keys look
/// "lost". Callers outside this crate (Tauri `lib.rs`) must use this.
pub fn dias_home_dir() -> PathBuf {
    // Renamed from Boom (2026-12-15): honour the legacy BOOM_HOME /
    // ~/.boom locations so existing installs keep their data until
    // the user moves it to DIAS_HOME / ~/.dias.
    for var in ["DIAS_HOME", "BOOM_HOME"] {
        if let Ok(dir) = std::env::var(var) {
            let dir = dir.trim();
            if !dir.is_empty() {
                return PathBuf::from(dir);
            }
        }
    }
    match dirs::home_dir() {
        Some(h) => {
            let dias = h.join(".dias");
            if !dias.exists() && h.join(".boom").exists() {
                h.join(".boom")
            } else {
                dias
            }
        }
        None => PathBuf::from(".dias"),
    }
}

/// Owner-read/write-only (Python: `CONFIG_MODE = 0o600`).
#[cfg(unix)]
const SECRET_FILE_MODE: u32 = 0o600;

/// Owner-only permissions on a secret file (Unix; a no-op on Windows).
#[cfg(unix)]
pub(crate) fn restrict_permissions(path: &std::path::Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(SECRET_FILE_MODE))
}

#[cfg(not(unix))]
pub(crate) fn restrict_permissions(_path: &std::path::Path) -> std::io::Result<()> {
    Ok(())
}

/// Atomic, owner-only write of a secret-bearing config file: the temp file
/// is created with mode 0600 *at creation* (no world-readable window
/// between create and chmod), then renamed, then the mode is re-applied
/// (rename can reset it on some filesystems). Returns the final path.
pub(crate) fn atomic_write_secret(
    dir: &std::path::Path,
    filename: &str,
    text: &str,
) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!("{filename}.tmp"));
    write_owner_only(&tmp, text.as_bytes())?;
    let final_path = dir.join(filename);
    std::fs::rename(&tmp, &final_path)?;
    restrict_permissions(&final_path)?;
    Ok(final_path)
}

/// Move a state file that exists but cannot be parsed aside to
/// `<name>.corrupt-<unix secs>` and log it loudly — the tickets.json
/// pattern (F6). Callers invoke this at the moment they would
/// otherwise overwrite the file with a default/empty state, so the
/// corrupt original (often the only evidence of a torn write, and
/// sometimes recoverable by hand) is never silently destroyed.
/// A failed rename is logged and otherwise ignored: the caller still
/// proceeds with its save.
pub(crate) fn quarantine_corrupt_file(path: &std::path::Path, store: &str) {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "state.json".to_string());
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let aside = path.with_file_name(format!("{name}.corrupt-{ts}"));
    match std::fs::rename(path, &aside) {
        Ok(()) => eprintln!(
            "{store}: {} is corrupt — moving it aside to {} and starting empty",
            path.display(),
            aside.display()
        ),
        Err(e) => eprintln!(
            "{store}: {} is corrupt but could not be moved aside ({e}); overwriting it",
            path.display()
        ),
    }
}

/// Write a file that is owner-only from the very first byte. On Unix the
/// file is created with mode 0600 via `OpenOptionsExt::mode` (same pattern
/// as `crate::connectors::write_secret_file_public`); elsewhere this falls
/// back to a plain write followed by the best-effort [`restrict_permissions`].
#[cfg(unix)]
fn write_owner_only(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    Ok(())
}

#[cfg(not(unix))]
fn write_owner_only(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    std::fs::write(path, bytes)?;
    restrict_permissions(path)
}

// The parallel-turn pool lives in `server::turn_pool`; re-exported
// here so construction sites that already name `state::TurnLocks`
// can name `state::TurnPool` the same way.
pub use super::turn_pool::TurnPool;

// ---------------------------------------------------------------------------
// AppState
// ---------------------------------------------------------------------------

/// One log entry in the /api/logs ring buffer: `{ts, msg}`.
#[derive(Clone, Debug, Serialize)]
pub struct LogEntry {
    pub ts: String,
    pub msg: String,
}

/// Per-conversation turn locks.
///
/// Turns serialize PER CONVERSATION (keys look like `bot:{id}`,
/// `group:{id}`, `chat:{session}`): a second concurrent turn for the
/// same conversation is refused (callers answer 429 "agent busy"), while
/// every other conversation runs in parallel. This replaced ONE global
/// turn mutex — with dozens of busy groups (e.g. 30 Zalo groups) a
/// single slow turn used to block the whole server. Acquiring is
/// try-only (nobody queues), and a key's entry is pruned when its last
/// guard drops, so the map stays sized to conversations active now.
#[derive(Default)]
pub struct TurnLocks {
    map: std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

/// The turn-lock / cancel-registry key for a 1:1 (DM) chat session
/// (`POST /api/chat`, channel runner). Every site that acquires,
/// scopes, cancels or probes a DM turn derives its key here so the
/// spellings can never drift apart.
pub fn chat_turn_key(session_id: &str) -> String {
    format!("chat:{session_id}")
}

/// The turn-lock / cancel-registry key for a bot group conversation
/// (`POST /api/bot-groups/{id}/message`).
pub fn group_turn_key(group_id: &str) -> String {
    format!("group:{group_id}")
}

/// The turn-lock / cancel-registry key for a single bot's 1:1 turn
/// (`POST /api/bots/{id}/message`, cron fires).
pub fn bot_turn_key(bot_id: &str) -> String {
    format!("bot:{bot_id}")
}

impl TurnLocks {
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether a turn is currently running under `key` (its lock is
    /// held). Unknown keys are never running. This only OBSERVES the
    /// lock: it briefly try-locks an idle key's mutex and releases it
    /// immediately, without creating a map entry.
    pub fn is_running(&self, key: &str) -> bool {
        let arc = {
            let Ok(map) = self.map.lock() else { return false };
            map.get(key).cloned()
        };
        match arc {
            Some(arc) => arc.try_lock().is_err(),
            None => false,
        }
    }

    /// Whether ANY tracked key starting with `prefix` currently has a
    /// turn running. Observation only, like [`TurnLocks::is_running`]:
    /// never creates map entries. Used to derive a bot's live status
    /// from its scoped chat sessions (`chat:botchat_<bot_id>_…`).
    pub fn any_running_prefix(&self, prefix: &str) -> bool {
        let arcs: Vec<Arc<tokio::sync::Mutex<()>>> = {
            let Ok(map) = self.map.lock() else { return false };
            map.iter()
                .filter(|(k, _)| k.starts_with(prefix))
                .map(|(_, v)| v.clone())
                .collect()
        };
        arcs.iter().any(|arc| arc.try_lock().is_err())
    }

    /// Try to take the lock for `key`; `None` when that conversation
    /// already has a turn running.
    pub fn try_acquire(self: &Arc<Self>, key: &str) -> Option<TurnGuard> {
        let arc = {
            let mut map = self.map.lock().ok()?;
            map.entry(key.to_string())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
                .clone()
        };
        let guard = arc.clone().try_lock_owned().ok()?;
        Some(TurnGuard {
            _guard: guard,
            locks: self.clone(),
            key: key.to_string(),
            arc,
        })
    }

    /// Conversation keys currently tracked (tests / diagnostics).
    pub fn tracked_keys(&self) -> usize {
        self.map.lock().map(|m| m.len()).unwrap_or(0)
    }
}

/// RAII guard for one conversation's turn lock. On drop it prunes the
/// key from the map when nothing else references it.
pub struct TurnGuard {
    _guard: tokio::sync::OwnedMutexGuard<()>,
    locks: Arc<TurnLocks>,
    key: String,
    arc: Arc<tokio::sync::Mutex<()>>,
}

impl Drop for TurnGuard {
    fn drop(&mut self) {
        // Strong count 3 at this point means this key is referenced by
        // exactly: the map's entry, this guard's `arc` field, and the
        // Arc retained inside the OwnedMutexGuard itself — nobody else
        // is holding or acquiring this key, so the entry can go. (The
        // turn's work is already finished when its guard drops, so a
        // fresh entry created right after this removal cannot overlap
        // any live turn.)
        if Arc::strong_count(&self.arc) == 3 {
            if let Ok(mut map) = self.locks.map.lock() {
                if map
                    .get(&self.key)
                    .is_some_and(|a| Arc::ptr_eq(a, &self.arc))
                {
                    map.remove(&self.key);
                }
            }
        }
    }
}

/// Shared server state. Everything is `Arc`-wrapped so handlers stay cheap
/// to clone; sibling workers inject their real implementations.
#[derive(Clone)]
pub struct AppState {
    pub harness: Arc<dyn Harness>,
    pub tools: Arc<dyn ToolRegistry>,
    pub providers: Arc<dyn ProviderRegistry>,
    pub storage: Arc<dyn Storage>,
    pub updater: Arc<dyn Updater>,
    /// Real channel connections (Telegram Bot API) + honest `unsupported`
    /// states for the platforms this build does not implement.
    pub channels: Arc<dyn ChannelRegistry>,
    /// BBP registry v2 (design §7.2): channel id → adapter/bridge
    /// handle. Additive alongside [`AppState::channels`] (Amendment
    /// A): new paths prefer an adapter here and fall back to the
    /// legacy registry when none is registered or it fails.
    pub channel_adapters: Arc<super::channels::adapter::AdapterRegistry>,
    /// Reported by /api/health and /api/version.
    pub version: String,
    /// Server start time for `uptime_sec`.
    pub start: Instant,
    /// Directory scanned by /api/skills (each subdir with SKILL.md).
    /// `None` → 0 skills, like a missing skills/ dir in Python.
    pub skills_dir: Option<PathBuf>,
    /// In-memory log ring buffer (newest last), cap [`LOG_MAX`].
    pub log: Arc<Mutex<VecDeque<LogEntry>>>,
    /// Serializes chat turns per conversation; a second concurrent turn
    /// for the SAME conversation gets 429 "agent busy", other
    /// conversations proceed in parallel. See [`TurnLocks`].
    pub turn: Arc<TurnLocks>,
    /// Budgeted parallel-turn pool for the surfaces migrated to the
    /// parallel-chat design (P1: `/api/chat`): turns run concurrently
    /// under per-conversation / per-bot / global budgets with a FIFO
    /// queue instead of a 429. See [`super::turn_pool::TurnPool`].
    pub pool: Arc<super::turn_pool::TurnPool>,
    /// Channel-name → display data for /api/channels/status details. Kept
    /// for API compatibility with Python's daemon-backed checks.
    pub daemon_wired: bool,
    /// Port this server is bound to (127.0.0.1 only). Routes that must tell
    /// an external party where to call back — OAuth `redirect_uri`s — build
    /// `http://127.0.0.1:{api_port}/...` from this instead of trusting the
    /// request's `Host` header (attacker-controlled). Set to the real bound
    /// port by `serve_on_port` / `spawn_server`; defaults to
    /// [`super::resolve_port`].
    pub api_port: u16,
    /// Random per-boot identity (128-bit hex), reported by `GET /api/health`
    /// and written (0600) to `$DIAS_HOME/.backend_id` by [`spawn_server`].
    /// The desktop app only adopts a port listener whose `instance_id`
    /// matches that file, so an unrelated process squatting on the port is
    /// never trusted as the backend.
    pub instance_id: String,
    /// MCP server manager (`$DIAS_HOME/mcp.json`). Also reachable via the
    /// tool registry; stored here for the `/api/mcp/*` management routes.
    pub mcp: Arc<dias_mcp::McpManager>,
    /// Durable ticket store (IDEA 1): every accepted channel /
    /// routine work item, persisted at `$DIAS_HOME/tickets.json`.
    /// See `server::tickets`.
    pub tickets: Arc<super::tickets::TicketStore>,
}

impl AppState {
    /// Append to the log ring buffer (Python: `api_log`), keeping at most
    /// [`LOG_MAX`] entries, message truncated to 500 chars.
    pub fn api_log(&self, msg: impl Into<String>) {
        let mut msg: String = msg.into();
        if msg.len() > 500 {
            msg.truncate(500);
        }
        let entry = LogEntry { ts: now_iso(), msg };
        if let Ok(mut log) = self.log.lock() {
            log.push_back(entry);
            while log.len() > LOG_MAX {
                log.pop_front();
            }
        }
    }
}

/// Current UTC time as `YYYY-MM-DDTHH:MM:SS` (Python: `isoformat(timespec="seconds")`).
pub fn now_iso() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S").to_string()
}

/// Current Unix epoch seconds (Python: `int(time.time())`).
pub fn now_epoch() -> i64 {
    chrono::Utc::now().timestamp()
}

/// Parse an ISO-8601 timestamp to epoch seconds; `None` on failure
/// (Python: `_parse_ts_iso`).
pub fn parse_ts_iso(ts: &str) -> Option<i64> {
    chrono::NaiveDateTime::parse_from_str(ts, "%Y-%m-%dT%H:%M:%S")
        .ok()
        .map(|dt| dt.and_utc().timestamp())
        .or_else(|| {
            chrono::DateTime::parse_from_rfc3339(ts)
                .ok()
                .map(|dt| dt.timestamp())
        })
}

/// Format Unix epoch seconds as `YYYY-MM-DDTHH:MM:SS` (UTC), the same shape
/// [`now_iso`] produces — used for session rows whose schema stores epoch
/// seconds while the API surface speaks ISO strings.
pub fn epoch_to_iso(epoch: i64) -> String {
    chrono::DateTime::from_timestamp(epoch, 0)
        .map(|dt| dt.format("%Y-%m-%dT%H:%M:%S").to_string())
        .unwrap_or_else(now_iso)
}

/// Split an item id into `(kind, name)` (Python: `MarketplaceBackend._split_id`).
/// Bare names resolve to an installed plugin first, then a builtin tool.
pub fn split_marketplace_id(
    item_id: &str,
    plugins: &HashMap<String, PluginMeta>,
    tool_names: &std::collections::HashSet<String>,
) -> Result<(String, String), MarketplaceError> {
    let id = item_id.trim();
    if id.is_empty() {
        return Err(MarketplaceError::new("item id is required", 400));
    }
    if let Some((prefix, name)) = id.split_once(':') {
        let (prefix, name) = (prefix.trim().to_lowercase(), name.trim());
        if prefix == "plugin" && !name.is_empty() {
            return Ok(("plugin".to_string(), name.to_string()));
        }
        if prefix == "tool" && !name.is_empty() {
            return Ok(("tool".to_string(), name.to_string()));
        }
        return Err(MarketplaceError::new(format!("invalid item id '{id}'"), 400));
    }
    if plugins.contains_key(id) {
        return Ok(("plugin".to_string(), id.to_string()));
    }
    if tool_names.contains(id) {
        return Ok(("tool".to_string(), id.to_string()));
    }
    Err(MarketplaceError::new(format!("item '{id}' not found"), 404))
}

/// Normalize a JSON value into a `Vec<String>` (Python: `_normalize_str_list`).
pub fn normalize_str_list(value: &Value, field: &str) -> Result<Vec<String>, String> {
    match value {
        Value::Null => Ok(Vec::new()),
        Value::Array(items) => {
            let mut out = Vec::new();
            for v in items {
                let s = match v {
                    Value::String(s) => s.trim().to_string(),
                    Value::Null => String::new(),
                    other => other.to_string().trim().to_string(),
                };
                if !s.is_empty() {
                    out.push(s);
                }
            }
            // De-duplicate while preserving order.
            let mut seen = std::collections::HashSet::new();
            out.retain(|s| seen.insert(s.clone()));
            Ok(out)
        }
        _ => Err(format!("{field} must be a list of strings or None")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn avatar_variant_accepts_the_accessory_segment() {
        // Pre-accessory forms keep validating byte-identically.
        assert_eq!(normalize_avatar_variant(None), Ok(None));
        assert_eq!(normalize_avatar_variant(Some("")), Ok(None));
        assert_eq!(
            normalize_avatar_variant(Some("blob")),
            Ok(Some("blob".to_string()))
        );
        assert_eq!(
            normalize_avatar_variant(Some("squircle.attentive")),
            Ok(Some("squircle.attentive".to_string()))
        );
        // The accessory third segment: every catalogue accessory.
        for acc in AVATAR_ACCESSORIES {
            let v = format!("blob.neutral.{acc}");
            assert_eq!(
                normalize_avatar_variant(Some(&v)),
                Ok(Some(v.clone())),
                "{v}"
            );
        }
        // Case-insensitive, stored lowercase.
        assert_eq!(
            normalize_avatar_variant(Some("Blob.Neutral.Crown")),
            Ok(Some("blob.neutral.crown".to_string()))
        );
        // An accessory cannot squat in the face segment, unknown
        // accessories are refused, and a fourth segment is refused.
        assert!(normalize_avatar_variant(Some("blob.crown")).is_err());
        assert!(normalize_avatar_variant(Some("blob.neutral.tophat")).is_err());
        assert!(normalize_avatar_variant(Some("blob.neutral.crown.extra")).is_err());
        // Rogue character ids pin verbatim (case-insensitive);
        // near-miss ids are refused.
        assert_eq!(AVATAR_CHARACTERS.len(), 30);
        for id in AVATAR_CHARACTERS {
            assert_eq!(
                normalize_avatar_variant(Some(id)),
                Ok(Some(id.to_string())),
                "{id}"
            );
        }
        assert_eq!(
            normalize_avatar_variant(Some("Daruma-Do")),
            Ok(Some("daruma-do".to_string()))
        );
        assert!(normalize_avatar_variant(Some("daruma-do.extra")).is_err());
        assert!(normalize_avatar_variant(Some("daruma")).is_err());
    }

    #[tokio::test]
    async fn turn_locks_serialize_per_key_and_prune() {
        let locks = Arc::new(TurnLocks::new());
        // Same key: second acquire refused while the first is held.
        let g1 = locks.try_acquire("group:a").expect("first acquire");
        assert!(locks.try_acquire("group:a").is_none());
        // Different key: fully independent (the 30-group case).
        let g2 = locks.try_acquire("group:b").expect("other key acquires");
        assert_eq!(locks.tracked_keys(), 2);
        // Dropping frees the key and prunes its entry.
        drop(g1);
        assert_eq!(locks.tracked_keys(), 1);
        let _g3 = locks.try_acquire("group:a").expect("reacquire after drop");
        drop(g2);
        drop(_g3);
        assert_eq!(locks.tracked_keys(), 0);
    }

    #[tokio::test]
    async fn turn_locks_any_running_prefix_observes_scoped_sessions() {
        let locks = Arc::new(TurnLocks::new());
        // Nothing tracked: no prefix reports running, and probing must
        // not create entries.
        assert!(!locks.any_running_prefix("chat:botchat_bot-1_"));
        assert_eq!(locks.tracked_keys(), 0);
        // A running scoped chat session for bot-1 is visible under its
        // own prefix only — bot-12's prefix must not match bot-1's keys
        // (the trailing underscore in the prefix is the guard).
        let g = locks
            .try_acquire("chat:botchat_bot-1_sess")
            .expect("acquire scoped chat key");
        assert!(locks.any_running_prefix("chat:botchat_bot-1_"));
        assert!(!locks.any_running_prefix("chat:botchat_bot-12_"));
        assert!(!locks.any_running_prefix("chat:botchat_bot-2_"));
        drop(g);
        assert!(!locks.any_running_prefix("chat:botchat_bot-1_"));
    }

    #[cfg(unix)]
    #[test]
    fn atomic_write_secret_creates_owner_only_file() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let path = atomic_write_secret(dir.path(), "secret.json", r#"{"k":"v"}"#)
            .expect("atomic_write_secret");
        assert_eq!(path, dir.path().join("secret.json"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), r#"{"k":"v"}"#);
        // The file must be owner-only from creation: no 0644 window where
        // another local user could read the secret before chmod ran.
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "secret file must be 0600, got {mode:o}");
        // No temp file left behind.
        assert!(!dir.path().join("secret.json.tmp").exists());
    }

    #[test]
    fn provider_config_debug_redacts_api_key() {
        let cfg = ProviderConfig {
            provider_id: "openai".to_string(),
            api_key: "shh-openai-key".to_string(),
            model: "gpt-x".to_string(),
            base_url: None,
            effort: None,
        };
        let dbg = format!("{cfg:?}");
        assert!(!dbg.contains("shh-openai-key"), "key leaked: {dbg}");
        assert!(dbg.contains("openai"), "non-secret field should print: {dbg}");
        assert!(dbg.contains("<redacted>"));
    }

    #[test]
    fn messenger_oauth_config_debug_redacts_secret() {
        let cfg = MessengerOAuthConfig {
            app_id: "app-7".to_string(),
            app_secret: "shh-messenger-secret".to_string(),
        };
        let dbg = format!("{cfg:?}");
        assert!(!dbg.contains("shh-messenger-secret"), "secret leaked: {dbg}");
        assert!(dbg.contains("app-7"), "non-secret field should print: {dbg}");
        assert!(dbg.contains("<redacted>"));
    }
}
