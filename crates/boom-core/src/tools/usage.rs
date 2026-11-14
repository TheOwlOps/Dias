//! `my_usage` — a bot reads its OWN token usage and estimated cost.
//!
//! Grok Bot shipped "the bot can access its own usage data, so you
//! can ask it to optimize some of these flows" (@mattyp, 2026-11-13);
//! this is Boom's version. The data is Boom's real per-turn ledger
//! (`$BOOM_HOME/usage.jsonl`, aggregated by
//! `crate::server::usage::bot_usage_detail` — the same path the
//! owner's per-bot Usage view reads, so the bot's numbers and the
//! owner's numbers can never drift apart).
//!
//! Isolation is structural, not a filter the model can widen: the
//! bot's identity comes from the turn context
//! (`BOT_FACTORY_CONTEXT.requester_bot_id`, set by the server around
//! every bot turn) and the tool takes NO bot parameter — a bot can
//! only ever see its own usage. Outside a bot turn there is no "own
//! usage" and the tool refuses to run.
//!
//! Honesty rules, inherited from the ledger: token counts are the
//! providers' own reported numbers; USD figures are ESTIMATES from
//! public list prices and are labeled as such in the result; a model
//! with no known price reports `cost_usd: null`, never a guess.

use async_trait::async_trait;
use serde_json::Value;

use super::{opt_str, schema_of, Tool, ToolError};
use crate::groups::bot_factory::BOT_FACTORY_CONTEXT;
use crate::server::usage::{BotUsageDetail, WINDOWS};

fn current_bot_id() -> Result<String, ToolError> {
    BOT_FACTORY_CONTEXT
        .try_with(|ctx| ctx.requester_bot_id.clone())
        .map_err(|_| {
            ToolError::Other(
                "usage is recorded per bot, and this conversation has no bot identity — \
                 there is no 'own usage' to report here"
                    .to_string(),
            )
        })
}

/// Share (0.0..=1.0) rendered as a one-decimal percentage number.
fn pct(share: f64) -> f64 {
    (share * 1000.0).round() / 10.0
}

/// The model-facing shape: compact and structured so the model can
/// summarize it and spot waste (a near-zero cache share, one model
/// dominating spend) without wading through the raw ledger.
fn detail_json(detail: &BotUsageDetail) -> Value {
    let mut out = serde_json::json!({
        "window": detail.window,
        "since": detail.since,
        "turns": detail.turns,
        "input_tokens": detail.input_tokens,
        "output_tokens": detail.output_tokens,
        "cache_read_tokens": detail.cache_read_tokens,
        "cache_write_tokens": detail.cache_write_tokens,
        "cache_read_share_pct": pct(detail.cache_read_share),
        "cost": {
            "usd": detail.total_cost_usd,
            "basis": "estimate",
            "note": "Estimated from public list prices (OpenRouter, cached) — not a \
                     provider bill. usd is null when any model you used has no known \
                     price; those rows still report their tokens with cost_usd null.",
        },
        "by_model": detail.by_model.iter().map(|m| serde_json::json!({
            "provider": m.provider,
            "model": m.model,
            "turns": m.turns,
            "input_tokens": m.input_tokens,
            "output_tokens": m.output_tokens,
            "cache_read_tokens": m.cache_read_tokens,
            "cache_read_share_pct": pct(m.cache_read_share),
            "cost_usd": m.cost_usd,
        })).collect::<Vec<_>>(),
    });
    if detail.by_model.is_empty() {
        out["note"] = Value::String(
            "No usage recorded for you in this window yet — the ledger only gains a \
             row when one of your turns completes."
                .to_string(),
        );
    }
    out
}

pub struct MyUsage;

#[async_trait]
impl Tool for MyUsage {
    fn name(&self) -> &str {
        "my_usage"
    }
    fn description(&self) -> &str {
        "Read YOUR OWN token usage and estimated cost from Boom's usage ledger: totals \
         for a window (today | 7d | 30d), your prompt-cache read share, and a per-model \
         breakdown. Use it when the owner asks how much you have used or spent, or to \
         audit your own consumption and suggest optimizations — e.g. a cache-read share \
         near zero on repeated similar prompts, or one expensive model dominating your \
         cost. You can only ever see your own usage, never another bot's. Cost figures \
         are ESTIMATES from public list prices, not a bill; say so when you quote them."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[(
                "window",
                "string",
                "Window to report: today | 7d | 30d (default 7d)",
            )],
            &[],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let bot_id = current_bot_id()?;
        let window = opt_str(&args, "window", "7d");
        if !WINDOWS.contains(&window) {
            return Err(ToolError::Other(format!(
                "unknown window {window:?} — use one of: {}",
                WINDOWS.join(", ")
            )));
        }
        let detail = crate::server::usage::bot_usage_detail(&bot_id, window)
            .await
            .ok_or_else(|| {
                ToolError::Other(format!("unknown window {window:?} — use today, 7d or 30d"))
            })?;
        Ok(detail_json(&detail))
    }
}

#[cfg(test)]
#[path = "usage_tests.rs"]
mod tests;
