//! `primary_note` — the Primary Bot's role-map note writer.
//!
//! The tool is a shell (Primary Bot design §3.4/§10.1-Q12):
//!
//! 1. It reads the [`PrimaryNoteContext`](crate::groups::primary_map::PrimaryNoteContext)
//!    from the tokio task-local — set by the turn routes around every
//!    bot turn, the same pattern as `dm_bot`'s `DM_CONTEXT`. Outside
//!    a bot turn the tool refuses to run.
//! 2. It delegates to the server-side
//!    [`PrimaryNoteExecutor`](crate::groups::primary_map::PrimaryNoteExecutor),
//!    which enforces every guard next to the store: the caller must
//!    be the roster's CURRENT designated primary (every bot sees
//!    this tool — Boom's all-tools rule — but the executor refuses
//!    every non-primary caller), the teammate name must resolve,
//!    the note passes the secret shield, and a note over 200 chars
//!    is refused rather than truncated.
//! 3. Refusals come back as structured `{ok: false, error}` results
//!    the primary can act on, in the `dm_bot` shape.

use async_trait::async_trait;
use serde_json::Value;

use super::{req_str, schema_of, Tool, ToolError};
use crate::groups::primary_map::PRIMARY_NOTE_CONTEXT;

pub struct PrimaryNote;

#[async_trait]
impl Tool for PrimaryNote {
    fn name(&self) -> &str {
        "primary_note"
    }

    fn description(&self) -> &str {
        "Save a short durable NOTE about a teammate in your Primary Bot role map: a strength, \
         a weakness, a reliability pattern, how they like tasks phrased. The note rides that \
         teammate's roster line in your coordination block on future turns, next to your tallied \
         delegation record (DMs sent / replied / timed out / failed, counted automatically). \
         ONLY the roster's designated primary bot can write notes — calls from any other bot are \
         refused. Max 200 characters; distil to the fact that changes who you pick next time. \
         Never put a secret (password, token, key) in a note — it will be refused."
    }

    fn schema(&self) -> Value {
        schema_of(
            &[
                (
                    "teammate_name",
                    "string",
                    "Teammate's @name from the roster (case-insensitive)",
                ),
                (
                    "note",
                    "string",
                    "The durable thing you learned about this teammate (max 200 chars)",
                ),
            ],
            &["teammate_name", "note"],
        )
    }

    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let teammate_name = req_str(&args, "teammate_name")?;
        let note = req_str(&args, "note")?;

        // The note context is scoped around every bot turn (1:1,
        // group, channel). `try_with` fails outside a scoped task →
        // clear refusal, not a panic (the dm_bot discipline).
        let fut = PRIMARY_NOTE_CONTEXT
            .try_with(|ctx| {
                let caller_bot_id = ctx.caller_bot_id.clone();
                let executor = ctx.executor.clone();
                async move { executor.record_note(&caller_bot_id, &teammate_name, &note).await }
            })
            .map_err(|_| {
                ToolError::InvalidArgs(
                    "primary_note is only available inside a bot turn.".to_string(),
                )
            })?;

        match fut.await {
            Ok(summary) => Ok(serde_json::json!({
                "ok": true,
                "note": summary,
            })),
            Err(reason) => Ok(serde_json::json!({
                "ok": false,
                "error": reason,
            })),
        }
    }
}
