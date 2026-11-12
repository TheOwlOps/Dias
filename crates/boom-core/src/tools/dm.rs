//! `dm_bot` — private bot-to-bot DM.
//!
//! When a specialist genuinely needs a teammate's expertise, it calls
//! `dm_bot` instead of (or in addition to) a transcript handoff. The tool:
//!
//! 1. Reads the [`DmContext`](crate::groups::dm::DmContext) from the tokio
//!    task-local — set by `bot_groups.rs` around every group turn, and
//!    by the cold-DM scopes around every other bot turn (1:1 chat,
//!    channel, routine). Outside a bot turn the tool refuses to run.
//! 2. Delegates to the [`DmExecutor`](crate::groups::dm::DmExecutor),
//!    which resolves `to_bot_name` against ALL bots (DMs are bot-to-bot,
//!    not group-bound), validates (depth cap, no ping-pong, no self-DM,
//!    task specificity, context cap, admin kill switch), persists the DM
//!    row, runs the recipient's turn with a 60s timeout, and returns
//!    the reply. A DM opened from a non-group turn is a *cold* DM and
//!    passes extra guards in the executor (send-side secret shield,
//!    daily caps, routine admission audit).
//! 3. Returns the reply as the tool result so the sender can synthesize it.

use async_trait::async_trait;
use serde_json::Value;

use super::{req_str, schema_of, Tool, ToolError};
use crate::groups::dm::{DM_CONTEXT, DM_TIMEOUT_SECS};

pub struct DmBot;

#[async_trait]
impl Tool for DmBot {
    fn name(&self) -> &str {
        "dm_bot"
    }

    fn description(&self) -> &str {
        "Send a PRIVATE direct message to another bot and get their reply back. Works from any \
         conversation — a group, a 1:1 chat, a channel or a routine: outside a group you are \
         opening a NEW private thread with that bot (a cold DM; it lands in their DM inbox). \
         Use ONLY when you genuinely need a teammate's expertise to complete your task — \
         not for chit-chat. The teammate replies to YOU (not to the user); you then synthesize \
         their answer into your own reply. \
         Task MUST be concrete: what to do, with what input, what output format (min 10 chars; \
         \"help me\" style vagueness is rejected). \
         Rules: never DM yourself; a DM chain is max 3 deep; you cannot DM a bot already in this chain; \
         cold DMs are rate-limited per day (per bot and per pair) and must never carry secrets."
    }

    fn schema(&self) -> Value {
        schema_of(
            &[
                (
                    "to_bot_name",
                    "string",
                    "Teammate's @name from the roster (case-insensitive)",
                ),
                (
                    "task",
                    "string",
                    "CONCRETE instruction: what to do, input, expected output format (min 10 chars)",
                ),
                (
                    "context",
                    "string",
                    "Relevant background for the task (optional, max 2000 chars)",
                ),
                (
                    "async",
                    "boolean",
                    "true = fire-and-forget: the teammate wakes in the background and their reply lands in the DM thread later; you do NOT get the reply in this call. Default false = wait for the reply.",
                ),
            ],
            &["to_bot_name", "task"],
        )
    }

    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let to_bot_name = req_str(&args, "to_bot_name")?;
        let task = req_str(&args, "task")?;
        let context = args
            .get("context")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();

        let fire_and_forget = args
            .get("async")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if fire_and_forget {
            let fut = DM_CONTEXT
                .try_with(|ctx| {
                    let ctx = ctx.clone();
                    let executor = ctx.executor.clone();
                    async move {
                        executor
                            .send_dm_async(&ctx, &to_bot_name, &task, &context)
                            .await
                    }
                })
                .map_err(|_| {
                    ToolError::InvalidArgs(
                        "dm_bot is only available inside a bot turn.".to_string(),
                    )
                })?;
            return match fut.await {
                Ok(dm_id) => Ok(serde_json::json!({
                    "ok": true,
                    "async": true,
                    "dm_id": dm_id,
                    "note": "Delivered. The teammate was woken in the background; their reply will appear in the DM thread when ready. Do not wait for it — continue your own work.",
                })),
                Err(reason) => Ok(serde_json::json!({
                    "ok": false,
                    "error": reason,
                })),
            };
        }

        // The DM context is scoped around every bot turn (group turns
        // by bot_groups.rs, other turns by the cold-DM scopes).
        // `try_with` fails outside a scoped task → clear error, not a panic.
        let fut = DM_CONTEXT
            .try_with(|ctx| {
                let ctx = ctx.clone();
                let executor = ctx.executor.clone();
                async move { executor.send_dm(&ctx, &to_bot_name, &task, &context).await }
            })
            .map_err(|_| {
                ToolError::InvalidArgs(
                    "dm_bot is only available inside a bot turn.".to_string(),
                )
            })?;

        // Enforce the 60s timeout around the whole DM round-trip.
        let result = tokio::time::timeout(std::time::Duration::from_secs(DM_TIMEOUT_SECS), fut)
            .await
            .map_err(|_| ToolError::Timeout(DM_TIMEOUT_SECS))?;

        match result {
            Ok(reply) => Ok(serde_json::json!({
                "ok": true,
                "reply": reply,
            })),
            Err(reason) => Ok(serde_json::json!({
                "ok": false,
                "error": reason,
            })),
        }
    }
}
