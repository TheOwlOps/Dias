//! Tests for the `my_usage` tool (tools/usage.rs).
//!
//! Each test seeds an isolated `$DIAS_HOME` (temp dir) with a
//! hand-written `usage.jsonl` and a fresh `pricing-cache.json` (so
//! pricing comes from the cache — no network), then executes the
//! tool inside a scoped bot-turn context. The DIAS_HOME env var is
//! process-global, so every test holds the crate's shared env lock
//! and restores the previous value afterwards.

use std::path::PathBuf;
use std::sync::Arc;

use super::*;
use crate::groups::bot_factory::{BotFactoryContext, BotFactoryExecutor, BOT_FACTORY_CONTEXT};
use crate::groups::bot_factory::{CreateBotRequest, CreatedBot};

struct StubExecutor;

#[async_trait::async_trait]
impl BotFactoryExecutor for StubExecutor {
    async fn create_bot(
        &self,
        _ctx: &BotFactoryContext,
        _req: &CreateBotRequest,
    ) -> Result<CreatedBot, String> {
        Err("stub".to_string())
    }
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// One ledger line, hand-built so the test controls every field.
fn line(
    ts: i64,
    provider: &str,
    model: &str,
    input: u64,
    output: u64,
    cr: u64,
    cw: u64,
    bot_id: Option<&str>,
) -> String {
    let mut v = serde_json::json!({
        "ts": ts,
        "provider": provider,
        "model": model,
        "input_tokens": input,
        "output_tokens": output,
    });
    if cr > 0 {
        v["cache_read_tokens"] = cr.into();
    }
    if cw > 0 {
        v["cache_write_tokens"] = cw.into();
    }
    if let Some(b) = bot_id {
        v["bot_id"] = b.into();
    }
    v.to_string()
}

/// Temp home with the seeded ledger + pricing cache; returns the
/// previous DIAS_HOME value for restoration.
fn seed_home(tag: &str, ledger: &[String]) -> (PathBuf, Option<std::ffi::OsString>) {
    let dir = std::env::temp_dir().join(format!(
        "dias-my-usage-test-{}-{}",
        std::process::id(),
        tag
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    if !ledger.is_empty() {
        std::fs::write(dir.join("usage.jsonl"), ledger.join("\n") + "\n").unwrap();
    }
    let pricing = serde_json::json!({
        "fetched_at": now(),
        "prices": {
            "claude-test-1": [10.0, 20.0],
            "gemini-test-1": [1.0, 2.0]
        }
    });
    std::fs::write(dir.join("pricing-cache.json"), pricing.to_string()).unwrap();
    let prev = std::env::var_os("DIAS_HOME");
    std::env::set_var("DIAS_HOME", &dir);
    (dir, prev)
}

fn restore_home(prev: Option<std::ffi::OsString>) {
    match prev {
        Some(v) => std::env::set_var("DIAS_HOME", v),
        None => std::env::remove_var("DIAS_HOME"),
    }
}

/// Ledger shared by the scoping/window tests: botA on two providers
/// (one record 10 days old), botB with a huge unpriced row, and one
/// unattributed owner turn.
fn shared_ledger() -> Vec<String> {
    let n = now();
    vec![
        line(n - 3_600, "anthropic", "claude-test-1", 100, 50, 300, 0, Some("botA")),
        line(n - 7_200, "anthropic", "claude-test-1", 100, 50, 100, 0, Some("botA")),
        line(n - 5_400, "antigravity", "gemini-test-1", 1000, 200, 250, 0, Some("botA")),
        line(n - 10 * 86_400, "anthropic", "claude-test-1", 777, 777, 0, 0, Some("botA")),
        line(n - 3_600, "openai", "gpt-secret-1", 999_999, 888_888, 0, 0, Some("botB")),
        line(n - 3_600, "openai", "gpt-secret-1", 555, 555, 0, 0, None),
    ]
}

async fn run_as(bot_id: &str, args: Value) -> Result<Value, ToolError> {
    let ctx = BotFactoryContext {
        executor: Arc::new(StubExecutor),
        group_id: None,
        requester_bot_id: bot_id.to_string(),
        requester_bot_name: "Test".to_string(),
    };
    BOT_FACTORY_CONTEXT
        .scope(ctx, async { MyUsage.execute(args).await })
        .await
}

#[tokio::test]
async fn bot_sees_only_its_own_usage_with_priced_breakdown() {
    let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
    let (_dir, prev) = seed_home("scope", &shared_ledger());

    let out = run_as("botA", serde_json::json!({ "window": "30d" }))
        .await
        .expect("botA usage");
    restore_home(prev);

    assert_eq!(out["window"], "30d");
    assert_eq!(out["turns"], 4);
    assert_eq!(out["input_tokens"], 1977);
    assert_eq!(out["output_tokens"], 1077);
    assert_eq!(out["cache_read_tokens"], 650);
    // Cache share: the 30d window includes the 10-day-old claude
    // record (777 in, 0 cache reads), so the claude prompt
    // denominator is 977+400=1377 and gemini's is 1000 →
    // 650/2377 = 27.3%.
    assert_eq!(out["cache_read_share_pct"], 27.3);
    // Cost is labeled an estimate, and fully priced here.
    assert_eq!(out["cost"]["basis"], "estimate");
    let usd = out["cost"]["usd"].as_f64().expect("priced total");
    assert!((usd - 0.02871).abs() < 1e-6, "usd={usd}");
    let rows = out["by_model"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    // Biggest total first in 30d: claude (977+877) over gemini (1200).
    assert_eq!(rows[0]["model"], "claude-test-1");
    assert_eq!(rows[0]["turns"], 3);
    // Anthropic accounting: 400 read of (977 in + 400 read) prompt —
    // the old record's uncached input dilutes the share.
    assert_eq!(rows[0]["cache_read_share_pct"], 29.0);
    assert_eq!(rows[1]["model"], "gemini-test-1");
    assert_eq!(rows[1]["cache_read_share_pct"], 25.0);
    // Isolation: nothing of botB (or the owner's unattributed turn)
    // leaks into botA's result.
    let text = out.to_string();
    assert!(!text.contains("gpt-secret-1"), "leaked model: {text}");
    assert!(!text.contains("999999"), "leaked tokens: {text}");
}

#[tokio::test]
async fn other_bot_sees_its_own_and_unpriced_cost_is_null_not_zero() {
    let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
    let (_dir, prev) = seed_home("other", &shared_ledger());

    let out = run_as("botB", serde_json::json!({ "window": "7d" }))
        .await
        .expect("botB usage");
    restore_home(prev);

    assert_eq!(out["turns"], 1);
    assert_eq!(out["input_tokens"], 999_999);
    let rows = out["by_model"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["model"], "gpt-secret-1");
    // No known price for gpt-secret-1: null, never a fabricated 0.
    assert!(rows[0]["cost_usd"].is_null());
    assert!(out["cost"]["usd"].is_null());
    let text = out.to_string();
    assert!(!text.contains("claude-test-1"), "leaked model: {text}");
}

#[tokio::test]
async fn window_cutoff_excludes_older_records() {
    let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
    let (_dir, prev) = seed_home("window", &shared_ledger());

    let out = run_as("botA", serde_json::json!({ "window": "7d" }))
        .await
        .expect("botA 7d usage");
    restore_home(prev);

    // The 10-day-old record drops out: 3 turns, no 777s anywhere.
    assert_eq!(out["turns"], 3);
    assert_eq!(out["input_tokens"], 1200);
    assert_eq!(out["output_tokens"], 300);
    assert!(!out.to_string().contains("777"));
}

#[tokio::test]
async fn empty_ledger_reports_zeroes_and_a_note() {
    let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
    let (_dir, prev) = seed_home("empty", &[]);

    let out = run_as("botA", serde_json::json!({})).await.expect("empty usage");
    restore_home(prev);

    assert_eq!(out["window"], "7d", "default window");
    assert_eq!(out["turns"], 0);
    assert_eq!(out["by_model"].as_array().unwrap().len(), 0);
    assert!(out["cost"]["usd"].is_null(), "empty window is not a $0 total");
    assert!(out["note"].as_str().unwrap().contains("No usage recorded"));
}

#[tokio::test]
async fn refuses_outside_a_bot_turn_and_on_bad_window() {
    let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
    let (_dir, prev) = seed_home("refuse", &shared_ledger());

    // No bot-turn context at all → refusal, not the owner's totals.
    let err = MyUsage.execute(serde_json::json!({})).await.unwrap_err();
    assert!(format!("{err:?}").contains("no bot identity"), "err: {err:?}");
    // A window the ledger doesn't know → a plain error listing them.
    let err = run_as("botA", serde_json::json!({ "window": "year" }))
        .await
        .unwrap_err();
    restore_home(prev);
    assert!(format!("{err:?}").contains("unknown window"), "err: {err:?}");
}
