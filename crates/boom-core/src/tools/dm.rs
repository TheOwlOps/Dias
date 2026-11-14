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
//!    row, runs the recipient's turn, and returns the reply. The wait
//!    here covers the recipient's FULL turn budget plus a grace
//!    ([`DM_TIMEOUT_SECS`]) — the executor's own terminal outcome
//!    (replied / failed / timed out) is what normally comes back; this
//!    timeout is only the backstop, and it answers with a structured
//!    no-result the sender can act on. A DM opened from a non-group
//!    turn is a *cold* DM and passes extra guards in the executor
//!    (send-side secret shield, daily caps, routine admission audit).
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
         Waiting is normal: a synchronous DM waits for the teammate's WHOLE turn — real \
         delegated work can take up to ~3 minutes — and the reply returns in THIS call. \
         Do not abandon the wait and redo the delegated work yourself. \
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
                    "true = fire-and-forget: the teammate wakes in the background and their reply lands in the DM thread later (in a group it is also put in front of you on your next turn there); you do NOT get the reply in this call. Default false = wait for the reply in this call.",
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
            // The delivery note differs by surface: inside a group,
            // the reply is also put in front of the sender on its
            // next group turn (the group's DM-results context); a
            // cold DM's reply lands in the DM thread only.
            let in_group = DM_CONTEXT
                .try_with(|ctx| ctx.group_id.is_some())
                .unwrap_or(false);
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
                    "note": if in_group {
                        "Delivered. The teammate was woken in the background; their reply will appear in the DM thread when ready and will be put in front of you here in the group on your next turn. Do not wait for it — continue your own work."
                    } else {
                        "Delivered. The teammate was woken in the background; their reply will appear in the DM thread when ready. Do not wait for it — continue your own work."
                    },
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
        // (The future below moves `to_bot_name`; keep a copy for the
        // backstop-timeout result.)
        let timeout_name = to_bot_name.clone();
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

        // Backstop around the whole DM round-trip. DM_TIMEOUT_SECS
        // covers the recipient's full leash plus a grace, so in
        // practice the executor's own terminal outcome returns first
        // (reply, failure, or its timed-out resolution); if this
        // clock ever wins, the DM is closed as timed out — say so in
        // a structured result the sender can act on (no result will
        // arrive later; never invent the teammate's answer), not a
        // bare timeout error.
        let result = match tokio::time::timeout(
            std::time::Duration::from_secs(DM_TIMEOUT_SECS),
            fut,
        )
        .await
        {
            Ok(r) => r,
            Err(_) => return Ok(dm_wait_timeout_result(&timeout_name)),
        };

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

/// The tool result for a synchronous DM wait that outlived even the
/// recipient's full budget plus grace: the DM is closed as timed
/// out, no result will arrive for this call, and the sender must not
/// present (or invent) a contribution from the teammate — it either
/// covers that part itself, as its own work, or says plainly that
/// the part could not be completed. Terminal honesty, in the same
/// `{ok, error}` shape as every other DM failure.
fn dm_wait_timeout_result(to_bot_name: &str) -> Value {
    serde_json::json!({
        "ok": false,
        "error": format!(
            "@{to_bot_name} did not reply within the DM time budget — the DM is closed \
             as timed out and no result will arrive later. Do not present or invent a \
             result from them: cover that part yourself as your own work, or tell the \
             user plainly that it could not be completed."
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wait_timeout_result_is_structured_and_terminal() {
        let out = dm_wait_timeout_result("DevOps");
        assert_eq!(out["ok"], serde_json::json!(false));
        let err = out["error"].as_str().unwrap();
        assert!(err.contains("@DevOps"), "names the teammate: {err}");
        assert!(err.contains("timed out"), "states the outcome: {err}");
        assert!(
            err.contains("no result will arrive later"),
            "terminal, not a 'still pending' limbo: {err}"
        );
        assert!(
            err.contains("Do not present or invent"),
            "anti-fabrication guidance: {err}"
        );
    }
}
