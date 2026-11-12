//! Bot factory: the machinery behind the `create_bot` tool.
//!
//! Grok Bot parity: "Your existing Bots can also suggest or create a
//! focused Bot when a job should have a long-lived owner." A bot that
//! discovers a missing specialty during a turn calls `create_bot`; the
//! new bot is a real, durable bot (same store as user-created bots),
//! optionally added to the caller's group (respecting the 2–6 size
//! rule at the storage layer: adding a 7th member fails honestly).
//!
//! The executor lives in the server layer (it needs the bot store);
//! this module holds the context + trait, mirroring `groups::dm`.

use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

/// Everything the factory needs to create one bot.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateBotRequest {
    /// Display name; must be unique across bots (bots are addressed
    /// by @name, so duplicates would make routing ambiguous).
    pub name: String,
    /// The bot's one primary job — becomes its description and the
    /// core of its system prompt.
    pub job: String,
    /// Optional avatar shape (one of the backend's known variants).
    pub avatar_variant: Option<String>,
    /// Optional avatar color (`#rgb` / `#rrggbb`).
    pub avatar_color: Option<String>,
    /// Add the new bot to the caller's current group when true.
    pub add_to_group: bool,
}

/// What a successful creation returns to the calling bot.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreatedBot {
    pub id: String,
    pub name: String,
    pub added_to_group: bool,
}

/// Runs one bot creation. Implemented in the server routes where the
/// bot store is available. `Err` is a plain-language reason the
/// calling bot can relay or work around.
#[async_trait]
pub trait BotFactoryExecutor: Send + Sync {
    async fn create_bot(
        &self,
        ctx: &BotFactoryContext,
        req: &CreateBotRequest,
    ) -> Result<CreatedBot, String>;
}

/// Per-turn context for the factory, set by the turn routes around
/// every bot turn (1:1 and group). Absent outside a bot turn — the
/// tool then refuses to run.
#[derive(Clone)]
pub struct BotFactoryContext {
    pub executor: Arc<dyn BotFactoryExecutor>,
    /// The group the calling bot is currently speaking in, if any.
    pub group_id: Option<String>,
    /// The bot making the request (audit + self-reference guards).
    pub requester_bot_id: String,
    pub requester_bot_name: String,
}

tokio::task_local! {
    pub static BOT_FACTORY_CONTEXT: BotFactoryContext;
}
