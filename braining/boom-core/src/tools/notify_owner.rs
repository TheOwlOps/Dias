//! `notify_owner` — a bot proactively messages its owner.
//!
//! The tool is a thin shell over
//! [`crate::server::proactive::send_bot_note_at`]: identity comes
//! from the turn context (`session_scope`), never from an
//! argument, and every guard lives next to the ledger in the
//! proactive module — the owner's per-bot/global off switch, the
//! secret shield (a note containing a tracked secret is refused,
//! never stored), the daily cap, and quiet-hours deferral.
//! Refusals come back as structured `{ok: false, error}` results
//! the bot can act on, in the `dm_bot` shape.

use async_trait::async_trait;
use serde_json::Value;

use super::{req_str, schema_of, Tool, ToolError};
use crate::server::proactive;
use crate::server::state::{boom_home_dir, Storage as _};

pub struct NotifyOwner;

#[async_trait]
impl Tool for NotifyOwner {
    fn name(&self) -> &str {
        "notify_owner"
    }

    fn description(&self) -> &str {
        "Send a proactive message to your owner in your direct (DM) conversation with them. \
         Use ONLY while running autonomously (a goal continuation, a routine, a long run) to \
         report an important milestone or an obstacle the owner should know about. Do NOT use \
         it for ordinary progress — autonomous runs already produce a shift report. The note \
         lands in the owner's DM with you; if you are already talking with the owner in that \
         DM, just reply normally instead. Notes are refused when the owner has turned \
         proactive messages off for you, when the daily proactive cap is reached, or when \
         the text contains sensitive data; during your quiet hours the note is deferred and \
         delivered when the quiet window ends."
    }

    fn schema(&self) -> Value {
        schema_of(
            &[(
                "text",
                "string",
                "The note for the owner (max 1000 chars): the milestone reached or the obstacle, plainly stated",
            )],
            &["text"],
        )
    }

    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        // Identity FIRST and only from the turn context: a
        // model-supplied bot id must never be able to speak as
        // another bot.
        let bot_id = super::session_scope::context_bot_id().ok_or_else(|| {
            ToolError::Other(
                "notify_owner only works inside a bot turn — the note belongs to the calling bot"
                    .to_string(),
            )
        })?;
        let session_id = super::session_scope::context_session_id().unwrap_or_default();
        let text = req_str(&args, "text")?;
        let text: String = text.chars().take(1000).collect();

        // The bot record + config live in the server storage; the
        // tool resolves them through the same on-disk store the
        // server uses (the price_watch / goals pattern: tools read
        // $BOOM_HOME stores directly).
        let home = boom_home_dir();
        let storage = crate::storage::server_storage::SqliteStorage::open_default()
            .map_err(|e| ToolError::Other(format!("notify_owner storage: {e}")))?;
        let bot = storage
            .get_bot(&bot_id)
            .ok_or_else(|| ToolError::Other(format!("bot not found: '{bot_id}'")))?;
        let now = crate::server::state::now_epoch();
        match proactive::send_bot_note_at(&home, &storage, &bot, &session_id, &text, now) {
            Ok(outcome) => Ok(serde_json::json!({
                "ok": true,
                "status": outcome.status_str(),
            })),
            Err(reason) => Ok(serde_json::json!({
                "ok": false,
                "error": reason,
            })),
        }
    }
}
