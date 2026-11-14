//! Persistent per-turn token usage + real cost estimation.
//!
//! Every completed LLM turn appends one JSON line to
//! `$BOOM_HOME/usage.jsonl` (best-effort: a failed write never fails the
//! turn). `GET /api/usage/summary` aggregates it per provider/model and
//! attaches a USD cost using live pricing from the OpenRouter models API
//! (cached 24h at `$BOOM_HOME/pricing-cache.json`; no API key needed).
//!
//! Pricing is honest about what it doesn't know: a model with no known
//! price reports its token counts with `cost_usd: null` instead of a
//! fabricated number.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use super::state::boom_home_dir;

const USAGE_FILE: &str = "usage.jsonl";
const PRICING_CACHE_FILE: &str = "pricing-cache.json";
/// Re-fetch pricing at most once a day.
const PRICING_TTL_SECS: u64 = 24 * 3600;

fn is_zero(v: &u64) -> bool {
    *v == 0
}

/// One completed turn. Appended to `usage.jsonl`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsageRecord {
    pub ts: i64,
    pub provider: String,
    pub model: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// Prompt-cache tokens the provider reported for this turn,
    /// recorded faithfully in the provider's own accounting:
    /// Anthropic's `input_tokens` EXCLUDES cache read/write tokens,
    /// while OpenAI/Codex/Gemini/Antigravity prompt counts INCLUDE
    /// cache reads in `input_tokens`. Zero when the provider
    /// reported nothing (never estimated). Older ledger lines have
    /// no fields at all and parse as 0.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub cache_read_tokens: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub cache_write_tokens: u64,
    /// Which bot ran this turn, when the turn belonged to one
    /// (1:1 bot chat, group turn, DM). `None` for the user's own
    /// main-chat turns. Older ledger lines have no field at all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_id: Option<String>,
}

fn usage_path() -> PathBuf {
    boom_home_dir().join(USAGE_FILE)
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Record one turn's token usage. Best-effort: I/O failures are swallowed
/// (logged to stderr) so usage tracking can never break a chat turn.
pub fn record_usage(
    provider_id: &str,
    model: &str,
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_write_tokens: u64,
    bot_id: Option<&str>,
) {
    if input_tokens == 0 && output_tokens == 0 && cache_read_tokens == 0 && cache_write_tokens == 0
    {
        return;
    }
    let rec = UsageRecord {
        ts: now_unix(),
        provider: provider_id.to_string(),
        model: model.to_string(),
        input_tokens,
        output_tokens,
        cache_read_tokens,
        cache_write_tokens,
        bot_id: bot_id.map(str::to_string),
    };
    let line = match serde_json::to_string(&rec) {
        Ok(l) => l,
        Err(_) => return,
    };
    let path = usage_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    use std::io::Write;
    match std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        Ok(mut f) => {
            if let Err(e) = writeln!(f, "{line}") {
                eprintln!("[boom-core] usage record write failed: {e}");
            }
        }
        Err(e) => eprintln!("[boom-core] usage record open failed: {e}"),
    }
}

/// Read every stored usage record. Corrupt lines are skipped, never fatal.
pub fn read_records() -> Vec<UsageRecord> {
    let Ok(content) = std::fs::read_to_string(usage_path()) else {
        return Vec::new();
    };
    content
        .lines()
        .filter_map(|l| serde_json::from_str::<UsageRecord>(l.trim()).ok())
        .collect()
}

// ---------------------------------------------------------------------------
// Pricing (OpenRouter, cached)
// ---------------------------------------------------------------------------

/// Cached pricing table: normalized model id → (input USD/1M, output USD/1M).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PricingCache {
    fetched_at: i64,
    /// e.g. `"gpt-4o" -> (2.5, 10.0)`.
    prices: BTreeMap<String, (f64, f64)>,
}

fn pricing_cache_path() -> PathBuf {
    boom_home_dir().join(PRICING_CACHE_FILE)
}

/// Normalize a model id for price lookup: lowercase, drop any
/// `provider/` prefix OpenRouter uses (`"openai/gpt-4o"` → `"gpt-4o"`).
fn normalize_model(model: &str) -> String {
    let m = model.trim().to_ascii_lowercase();
    m.rsplit('/').next().unwrap_or(&m).to_string()
}

fn read_pricing_cache() -> Option<PricingCache> {
    let content = std::fs::read_to_string(pricing_cache_path()).ok()?;
    let cache: PricingCache = serde_json::from_str(&content).ok()?;
    if now_unix() - cache.fetched_at > PRICING_TTL_SECS as i64 {
        return None;
    }
    Some(cache)
}

/// Fetch the OpenRouter models list and build a price table. `None` on any
/// failure — callers fall back to "unknown price", never a guess.
async fn fetch_pricing() -> Option<PricingCache> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(20))
        .build()
        .ok()?;
    let resp = client
        .get("https://openrouter.ai/api/v1/models")
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body: serde_json::Value = resp.json().await.ok()?;
    let mut prices = BTreeMap::new();
    for m in body.get("data")?.as_array()? {
        let id = m.get("id")?.as_str()?;
        let pricing = m.get("pricing")?;
        let prompt: f64 = pricing.get("prompt")?.as_str()?.parse().ok()?;
        let completion: f64 = pricing.get("completion")?.as_str()?.parse().ok()?;
        // OpenRouter quotes USD per 1M tokens already.
        prices.insert(normalize_model(id), (prompt, completion));
    }
    let cache = PricingCache {
        fetched_at: now_unix(),
        prices,
    };
    // Best-effort cache write.
    if let Ok(json) = serde_json::to_string(&cache) {
        let path = pricing_cache_path();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(path, json);
    }
    Some(cache)
}

/// USD per 1M tokens for (input, output), or `None` when the model has no
/// known price. Uses the 24h cache; refreshes in the background on miss.
pub async fn price_for(model: &str) -> Option<(f64, f64)> {
    let key = normalize_model(model);
    if let Some(cache) = read_pricing_cache() {
        return cache.prices.get(&key).copied();
    }
    fetch_pricing().await?.prices.get(&key).copied()
}

// ---------------------------------------------------------------------------
// Summary
// ---------------------------------------------------------------------------

/// Costed usage for one (provider, model) pair.
#[derive(Debug, Clone, Serialize)]
pub struct ProviderUsage {
    pub provider: String,
    pub model: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// Provider-reported prompt-cache reads/writes summed over the
    /// window (see [`UsageRecord`] for the per-family accounting
    /// caveat — derive a hit rate per family, never across them).
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub turns: u64,
    /// `None` when no price is known for the model — never fabricated.
    pub cost_usd: Option<f64>,
}

/// Costed usage for one bot across all providers/models it ran on.
#[derive(Debug, Clone, Serialize)]
pub struct BotUsage {
    pub bot_id: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub turns: u64,
    /// `None` when any contributing model has no known price — the
    /// priced part is never presented as the bot's total.
    pub cost_usd: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct UsageSummary {
    pub by_provider: Vec<ProviderUsage>,
    pub by_bot: Vec<BotUsage>,
    pub total_input_tokens: u64,
    pub total_output_tokens: u64,
    pub total_cache_read_tokens: u64,
    pub total_cache_write_tokens: u64,
    pub total_turns: u64,
    /// Sum over providers with known prices only.
    pub total_cost_usd: f64,
    pub pricing_as_of: Option<i64>,
}

/// Aggregate all stored records, attaching live prices. Records from the
/// last `days` days only (`days <= 0` = all time).
pub async fn summarize(days: i64) -> UsageSummary {
    let cutoff = if days > 0 {
        now_unix() - days * 86400
    } else {
        0
    };
    let mut agg: BTreeMap<(String, String), (u64, u64, u64, u64, u64)> = BTreeMap::new();
    let mut bot_agg: BTreeMap<(String, String), (u64, u64, u64, u64, u64)> = BTreeMap::new();
    for r in read_records() {
        if r.ts < cutoff {
            continue;
        }
        let e = agg
            .entry((r.provider.clone(), r.model.clone()))
            .or_insert((0, 0, 0, 0, 0));
        e.0 = e.0.saturating_add(r.input_tokens);
        e.1 = e.1.saturating_add(r.output_tokens);
        e.2 = e.2.saturating_add(r.cache_read_tokens);
        e.3 = e.3.saturating_add(r.cache_write_tokens);
        e.4 += 1;
        if let Some(bot_id) = &r.bot_id {
            let be = bot_agg
                .entry((bot_id.clone(), r.model.clone()))
                .or_insert((0, 0, 0, 0, 0));
            be.0 = be.0.saturating_add(r.input_tokens);
            be.1 = be.1.saturating_add(r.output_tokens);
            be.2 = be.2.saturating_add(r.cache_read_tokens);
            be.3 = be.3.saturating_add(r.cache_write_tokens);
            be.4 += 1;
        }
    }
    let mut by_provider = Vec::new();
    let mut total_cost = 0.0;
    let mut total_in = 0u64;
    let mut total_out = 0u64;
    let mut total_cache_read = 0u64;
    let mut total_cache_write = 0u64;
    let mut total_turns = 0u64;
    for ((provider, model), (input, output, cache_read, cache_write, turns)) in agg {
        let cost_usd = price_for(&model).await.map(|(pi, po)| {
            input as f64 / 1_000_000.0 * pi + output as f64 / 1_000_000.0 * po
        });
        if let Some(c) = cost_usd {
            total_cost += c;
        }
        total_in = total_in.saturating_add(input);
        total_out = total_out.saturating_add(output);
        total_cache_read = total_cache_read.saturating_add(cache_read);
        total_cache_write = total_cache_write.saturating_add(cache_write);
        total_turns += turns;
        by_provider.push(ProviderUsage {
            provider,
            model,
            input_tokens: input,
            output_tokens: output,
            cache_read_tokens: cache_read,
            cache_write_tokens: cache_write,
            turns,
            cost_usd,
        });
    }
    // Most expensive first.
    by_provider.sort_by(|a, b| {
        b.cost_usd
            .unwrap_or(-1.0)
            .partial_cmp(&a.cost_usd.unwrap_or(-1.0))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    // Fold the per-(bot, model) buckets into per-bot totals. A bot's
    // cost is only reported when EVERY model it used has a price.
    let mut bot_fold: BTreeMap<String, (u64, u64, u64, u64, u64, f64, bool)> = BTreeMap::new();
    for ((bot_id, model), (input, output, cache_read, cache_write, turns)) in bot_agg {
        let cost = price_for(&model).await.map(|(pi, po)| {
            input as f64 / 1_000_000.0 * pi + output as f64 / 1_000_000.0 * po
        });
        let e = bot_fold.entry(bot_id).or_insert((0, 0, 0, 0, 0, 0.0, true));
        e.0 = e.0.saturating_add(input);
        e.1 = e.1.saturating_add(output);
        e.2 = e.2.saturating_add(cache_read);
        e.3 = e.3.saturating_add(cache_write);
        e.4 += turns;
        match cost {
            Some(c) => e.5 += c,
            None => e.6 = false,
        }
    }
    let mut by_bot: Vec<BotUsage> = bot_fold
        .into_iter()
        .map(
            |(bot_id, (input, output, cache_read, cache_write, turns, cost, fully_priced))| {
                BotUsage {
                    bot_id,
                    input_tokens: input,
                    output_tokens: output,
                    cache_read_tokens: cache_read,
                    cache_write_tokens: cache_write,
                    turns,
                    cost_usd: if fully_priced { Some(cost) } else { None },
                }
            },
        )
        .collect();
    by_bot.sort_by(|a, b| {
        (b.input_tokens + b.output_tokens).cmp(&(a.input_tokens + a.output_tokens))
    });
    let pricing_as_of = read_pricing_cache().map(|c| c.fetched_at);
    UsageSummary {
        by_provider,
        by_bot,
        total_input_tokens: total_in,
        total_output_tokens: total_out,
        total_cache_read_tokens: total_cache_read,
        total_cache_write_tokens: total_cache_write,
        total_turns: total_turns,
        total_cost_usd: total_cost,
        pricing_as_of,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_record_bot_id_roundtrips_and_old_lines_parse() {
        let rec = UsageRecord {
            ts: 1,
            provider: "antigravity".to_string(),
            model: "gemini-3-flash".to_string(),
            input_tokens: 10,
            output_tokens: 5,
            cache_read_tokens: 7,
            cache_write_tokens: 0,
            bot_id: Some("bot_1".to_string()),
        };
        let line = serde_json::to_string(&rec).unwrap();
        assert!(line.contains("\"bot_id\":\"bot_1\""));
        // Cache counters serialize when non-zero, and are omitted at
        // zero so ordinary lines stay byte-identical to before.
        assert!(line.contains("\"cache_read_tokens\":7"));
        assert!(!line.contains("cache_write_tokens"));
        let back: UsageRecord = serde_json::from_str(&line).unwrap();
        assert_eq!(back.bot_id.as_deref(), Some("bot_1"));
        assert_eq!(back.cache_read_tokens, 7);
        assert_eq!(back.cache_write_tokens, 0);
        // Ledger lines written before per-bot attribution have no
        // bot_id field and must still parse.
        let old: UsageRecord = serde_json::from_str(
            r#"{"ts":1,"provider":"p","model":"m","input_tokens":1,"output_tokens":2}"#,
        )
        .unwrap();
        assert_eq!(old.bot_id, None);
        // …and before cache attribution: counters default to 0
        // ("not reported"), never invented.
        assert_eq!(old.cache_read_tokens, 0);
        assert_eq!(old.cache_write_tokens, 0);
    }

    #[test]
    fn normalize_model_strips_prefix() {
        assert_eq!(normalize_model("openai/gpt-4o"), "gpt-4o");
        assert_eq!(normalize_model("GPT-4o"), "gpt-4o");
        assert_eq!(normalize_model("claude-sonnet-5-5"), "claude-sonnet-5-5");
    }

    #[test]
    fn effort_level_parse() {
        use crate::providers::EffortLevel;
        assert_eq!(EffortLevel::parse("high"), Some(EffortLevel::High));
        assert_eq!(EffortLevel::parse("LOW"), Some(EffortLevel::Low));
        assert_eq!(EffortLevel::parse("bogus"), None);
        assert_eq!(EffortLevel::parse(""), None);
    }
}
