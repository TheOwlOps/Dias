//! `create_bot` — let a bot create a new focused teammate bot.
//!
//! Mirrors the `dm_bot` tool's shape: it reads the
//! [`BotFactoryContext`](crate::groups::bot_factory::BotFactoryContext)
//! from the tokio task-local (set by the turn routes around every bot
//! turn) and delegates to the server-layer executor, which validates
//! the request and persists a real bot. Outside a bot turn the tool
//! refuses to run.

use async_trait::async_trait;
use serde_json::Value;

use super::{req_str, schema_of, Tool, ToolError};
use crate::groups::bot_factory::{CreateBotRequest, BOT_FACTORY_CONTEXT};

pub struct CreateBot;

#[async_trait]
impl Tool for CreateBot {
    fn name(&self) -> &str {
        "create_bot"
    }

    fn description(&self) -> &str {
        "Create a NEW focused teammate bot when a job needs a long-lived specialist owner \
         that no current teammate covers. The new bot is a real bot with its own \
         conversation and memory; it appears in the sidebar immediately. \
         Give it ONE primary job, written as a clear role description (min 20 chars). \
         Do NOT create a bot for a one-off subtask you can hand off or DM about — \
         only when the role will be needed repeatedly. Names must be unique. \
         Set add_to_group=true to also add the new bot to your current group \
         (groups hold at most 6 bots)."
    }

    fn schema(&self) -> Value {
        schema_of(
            &[
                ("name", "string", "Unique display name for the new bot"),
                (
                    "job",
                    "string",
                    "Its ONE primary job as a role description (min 20 chars)",
                ),
                (
                    "avatar_variant",
                    "string",
                    "Optional avatar shape: flower, blob, hat, amoeba, squircle, drop, gem, star, cloud, oval, wave, puff",
                ),
                (
                    "avatar_color",
                    "string",
                    "Optional avatar color as #rrggbb",
                ),
                (
                    "add_to_group",
                    "boolean",
                    "Also add the new bot to the current group (default false)",
                ),
            ],
            &["name", "job"],
        )
    }

    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let name = req_str(&args, "name")?;
        let job = req_str(&args, "job")?;
        let req = CreateBotRequest {
            name,
            job,
            avatar_variant: args
                .get("avatar_variant")
                .and_then(Value::as_str)
                .map(str::to_string),
            avatar_color: args
                .get("avatar_color")
                .and_then(Value::as_str)
                .map(str::to_string),
            add_to_group: args
                .get("add_to_group")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        };
        let fut = BOT_FACTORY_CONTEXT
            .try_with(|ctx| {
                let ctx = ctx.clone();
                let executor = ctx.executor.clone();
                async move { executor.create_bot(&ctx, &req).await }
            })
            .map_err(|_| {
                ToolError::InvalidArgs(
                    "create_bot is only available during a bot turn.".to_string(),
                )
            })?;
        match fut.await {
            Ok(created) => Ok(serde_json::json!({
                "ok": true,
                "bot_id": created.id,
                "name": created.name,
                "added_to_group": created.added_to_group,
            })),
            Err(reason) => Ok(serde_json::json!({
                "ok": false,
                "error": reason,
            })),
        }
    }
}
