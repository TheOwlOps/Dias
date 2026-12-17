//! Persistent per-turn token usage + real cost estimation.
//!
//! Every completed LLM turn appends one JSON line to
//! `$DIAS_HOME/usage.jsonl` (best-effort: a failed write never fails the
//! turn). `GET /api/usage/summary` aggregates it per provider/model and
//! attaches a USD cost using live pricing from the OpenRouter models API
//! (cached 24h at `$DIAS_HOME/pricing-cache.json`; no API key needed).
//!
//! Pricing is honest about what it doesn't know: a model with no known
//! price reports its token counts with `cost_usd: null` instead of a
//! fabricated number.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use super::state::dias_home_dir;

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
    /// The session this turn ran in, when the caller knows it.
    /// The session namespace is what separates a bot's background
    /// turns from its owner conversations in the ledger: routine
    /// fires run in `cron_<job_id>`, bot-to-bot DM turns in
    /// `botmsg_dm_<bot>`, channel turns in `chan_…`. Without it, a
    /// background turn's spend was visible only as an unattributed
    /// part of the bot's totals. Older ledger lines have no field
    /// at all and parse as `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

fn usage_path() -> PathBuf {
    dias_home_dir().join(USAGE_FILE)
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
    session_id: Option<&str>,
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
        session_id: session_id.map(str::to_string),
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
                eprintln!("[dias-core] usage record write failed: {e}");
            }
        }
        Err(e) => eprintln!("[dias-core] usage record open failed: {e}"),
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
    dias_home_dir().join(PRICING_CACHE_FILE)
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

// ---------------------------------------------------------------------------
// Per-bot detail — the bot's own usage (bot tool) and the owner's
// per-bot view share this ONE aggregation path over the same ledger.
// ---------------------------------------------------------------------------

/// Providers whose prompt accounting EXCLUDES cache tokens from
/// `input_tokens` (the Anthropic family — see [`UsageRecord`]). For
/// every other family the prompt count already includes cache reads,
/// so a cache-read share must be derived per family, never across
/// them.
fn anthropic_accounting(provider: &str) -> bool {
    matches!(provider, "anthropic" | "claude-oauth")
}

/// The prompt-token total a cache-read share is measured against,
/// under the provider family's own accounting.
fn prompt_denominator(provider: &str, input: u64, cache_read: u64, cache_write: u64) -> u64 {
    if anthropic_accounting(provider) {
        input
            .saturating_add(cache_read)
            .saturating_add(cache_write)
    } else {
        input.saturating_add(cache_write)
    }
}

/// Cache-read share (0.0..=1.0) for one (provider, model) bucket.
fn cache_share(provider: &str, input: u64, cache_read: u64, cache_write: u64) -> f64 {
    let denom = prompt_denominator(provider, input, cache_read, cache_write);
    if denom == 0 {
        0.0
    } else {
        cache_read as f64 / denom as f64
    }
}

/// The window names accepted by the bot tool and the owner view.
pub const WINDOWS: [&str; 3] = ["today", "7d", "30d"];

/// Start-of-window (unix seconds) for a named window, or `None` for
/// an unknown name. `"today"` starts at local midnight; `"7d"`/`"30d"`
/// are rolling windows ending at `now`.
pub fn window_since(window: &str, now: i64) -> Option<i64> {
    match window {
        "7d" => Some(now - 7 * 86_400),
        "30d" => Some(now - 30 * 86_400),
        "today" => Some(local_day_start(now)),
        _ => None,
    }
}

fn local_day_start(now: i64) -> i64 {
    use chrono::TimeZone;
    let fallback = now - now.rem_euclid(86_400);
    let Some(dt) = chrono::Local.timestamp_opt(now, 0).single() else {
        return fallback;
    };
    let Some(midnight) = dt.date_naive().and_hms_opt(0, 0, 0) else {
        return fallback;
    };
    chrono::Local
        .from_local_datetime(&midnight)
        .earliest()
        .map(|d| d.timestamp())
        .unwrap_or(fallback)
}

/// Raw token counts for one (provider, model) pair in one bot's
/// ledger slice — the pure aggregation, before pricing is attached.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotModelCounts {
    pub provider: String,
    pub model: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub turns: u64,
}

/// Aggregate `records` down to ONE bot's rows at/after `since`.
/// Records attributed to another bot — or to no bot (the owner's own
/// main-chat turns) — never enter the result: this filter is the
/// per-bot isolation boundary for every consumer of this module's
/// per-bot views. Rows are sorted by total tokens, biggest first.
pub fn aggregate_bot_records(
    records: &[UsageRecord],
    bot_id: &str,
    since: i64,
) -> Vec<BotModelCounts> {
    let mut agg: BTreeMap<(String, String), BotModelCounts> = BTreeMap::new();
    for r in records {
        if r.ts < since || r.bot_id.as_deref() != Some(bot_id) {
            continue;
        }
        let e = agg
            .entry((r.provider.clone(), r.model.clone()))
            .or_insert_with(|| BotModelCounts {
                provider: r.provider.clone(),
                model: r.model.clone(),
                input_tokens: 0,
                output_tokens: 0,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                turns: 0,
            });
        e.input_tokens = e.input_tokens.saturating_add(r.input_tokens);
        e.output_tokens = e.output_tokens.saturating_add(r.output_tokens);
        e.cache_read_tokens = e.cache_read_tokens.saturating_add(r.cache_read_tokens);
        e.cache_write_tokens = e.cache_write_tokens.saturating_add(r.cache_write_tokens);
        e.turns += 1;
    }
    let mut rows: Vec<BotModelCounts> = agg.into_values().collect();
    rows.sort_by(|a, b| {
        (b.input_tokens + b.output_tokens).cmp(&(a.input_tokens + a.output_tokens))
    });
    rows
}

/// One (provider, model) row of a bot's usage, priced.
#[derive(Debug, Clone, Serialize)]
pub struct BotModelUsage {
    pub provider: String,
    pub model: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub turns: u64,
    /// Share of prompt tokens served from the provider's prompt
    /// cache (0.0..=1.0), derived under the family's accounting.
    pub cache_read_share: f64,
    /// `None` when no price is known for the model — never fabricated.
    pub cost_usd: Option<f64>,
}

/// A bot's own usage over a named window: totals, the overall
/// cache-read share, and the per-model breakdown.
#[derive(Debug, Clone, Serialize)]
pub struct BotUsageDetail {
    pub bot_id: String,
    pub window: String,
    pub since: i64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub turns: u64,
    pub cache_read_share: f64,
    /// `Some` only when EVERY row's model has a known price; `None`
    /// when any row is unpriced — and when the window has no rows at
    /// all, so an empty window never reads as a $0 total.
    pub total_cost_usd: Option<f64>,
    /// Costs in this module are always estimates from public list
    /// prices (see the module docs) — this flag keeps that label
    /// attached to the data wherever it travels.
    pub cost_is_estimate: bool,
    pub by_model: Vec<BotModelUsage>,
    pub pricing_as_of: Option<i64>,
}

/// The bot's own usage detail over `window` (`"today" | "7d" |
/// "30d"`), priced exactly the way [`summarize`] prices the owner
/// summary — same ledger, same pricing cache, no second accounting
/// path. `None` for an unknown window name.
pub async fn bot_usage_detail(bot_id: &str, window: &str) -> Option<BotUsageDetail> {
    let now = now_unix();
    let since = window_since(window, now)?;
    let counts = aggregate_bot_records(&read_records(), bot_id, since);
    let mut by_model = Vec::with_capacity(counts.len());
    let (mut t_in, mut t_out, mut t_cr, mut t_cw, mut t_turns) = (0u64, 0u64, 0u64, 0u64, 0u64);
    let mut denom_sum = 0u64;
    let mut total_cost = 0.0f64;
    let mut fully_priced = !counts.is_empty();
    for c in counts {
        let cost_usd = price_for(&c.model).await.map(|(pi, po)| {
            c.input_tokens as f64 / 1_000_000.0 * pi + c.output_tokens as f64 / 1_000_000.0 * po
        });
        match cost_usd {
            Some(v) => total_cost += v,
            None => fully_priced = false,
        }
        t_in = t_in.saturating_add(c.input_tokens);
        t_out = t_out.saturating_add(c.output_tokens);
        t_cr = t_cr.saturating_add(c.cache_read_tokens);
        t_cw = t_cw.saturating_add(c.cache_write_tokens);
        t_turns += c.turns;
        denom_sum = denom_sum.saturating_add(prompt_denominator(
            &c.provider,
            c.input_tokens,
            c.cache_read_tokens,
            c.cache_write_tokens,
        ));
        by_model.push(BotModelUsage {
            cache_read_share: cache_share(
                &c.provider,
                c.input_tokens,
                c.cache_read_tokens,
                c.cache_write_tokens,
            ),
            provider: c.provider,
            model: c.model,
            input_tokens: c.input_tokens,
            output_tokens: c.output_tokens,
            cache_read_tokens: c.cache_read_tokens,
            cache_write_tokens: c.cache_write_tokens,
            turns: c.turns,
            cost_usd,
        });
    }
    Some(BotUsageDetail {
        bot_id: bot_id.to_string(),
        window: window.to_string(),
        since,
        input_tokens: t_in,
        output_tokens: t_out,
        cache_read_tokens: t_cr,
        cache_write_tokens: t_cw,
        turns: t_turns,
        cache_read_share: if denom_sum == 0 {
            0.0
        } else {
            t_cr as f64 / denom_sum as f64
        },
        total_cost_usd: if fully_priced { Some(total_cost) } else { None },
        cost_is_estimate: true,
        by_model,
        pricing_as_of: read_pricing_cache().map(|c| c.fetched_at),
    })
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
            session_id: Some("cron_job_9".to_string()),
        };
        let line = serde_json::to_string(&rec).unwrap();
        assert!(line.contains("\"bot_id\":\"bot_1\""));
        assert!(line.contains("\"session_id\":\"cron_job_9\""));
        // Cache counters serialize when non-zero, and are omitted at
        // zero so ordinary lines stay byte-identical to before.
        assert!(line.contains("\"cache_read_tokens\":7"));
        assert!(!line.contains("cache_write_tokens"));
        let back: UsageRecord = serde_json::from_str(&line).unwrap();
        assert_eq!(back.bot_id.as_deref(), Some("bot_1"));
        assert_eq!(back.session_id.as_deref(), Some("cron_job_9"));
        assert_eq!(back.cache_read_tokens, 7);
        assert_eq!(back.cache_write_tokens, 0);
        // Ledger lines written before per-bot attribution have no
        // bot_id field and must still parse.
        let old: UsageRecord = serde_json::from_str(
            r#"{"ts":1,"provider":"p","model":"m","input_tokens":1,"output_tokens":2}"#,
        )
        .unwrap();
        assert_eq!(old.bot_id, None);
        // …and before session attribution: `None` ("not recorded"),
        // never a guessed namespace.
        assert_eq!(old.session_id, None);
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

    fn rec(
        ts: i64,
        provider: &str,
        model: &str,
        input: u64,
        output: u64,
        cr: u64,
        cw: u64,
        bot_id: Option<&str>,
    ) -> UsageRecord {
        UsageRecord {
            ts,
            provider: provider.to_string(),
            model: model.to_string(),
            input_tokens: input,
            output_tokens: output,
            cache_read_tokens: cr,
            cache_write_tokens: cw,
            bot_id: bot_id.map(str::to_string),
            session_id: None,
        }
    }

    #[test]
    fn window_since_math() {
        let now = 1_700_000_000;
        assert_eq!(window_since("7d", now), Some(now - 7 * 86_400));
        assert_eq!(window_since("30d", now), Some(now - 30 * 86_400));
        assert_eq!(window_since("bogus", now), None);
        assert_eq!(window_since("", now), None);
        let today = window_since("today", now).unwrap();
        // Local midnight: at or before now, less than a day back, and
        // re-deriving it from the returned instant is a fixed point.
        assert!(today <= now && now - today < 86_400, "today={today}");
        assert_eq!(window_since("today", today + 3_600), Some(today));
    }

    #[test]
    fn aggregate_bot_records_scopes_to_one_bot_and_window() {
        let now = 1_700_000_000;
        let records = vec![
            rec(now - 10, "anthropic", "claude-x", 100, 50, 300, 0, Some("botA")),
            rec(now - 20, "anthropic", "claude-x", 100, 50, 100, 0, Some("botA")),
            rec(now - 30, "antigravity", "gemini-x", 1000, 200, 250, 0, Some("botA")),
            // Another bot's usage — must never appear in botA's rows.
            rec(now - 10, "openai", "gpt-x", 999_999, 999_999, 0, 0, Some("botB")),
            // The owner's own main-chat turns (no bot) — not botA's.
            rec(now - 10, "openai", "gpt-x", 555, 555, 0, 0, None),
            // Before the window — excluded by the cutoff.
            rec(now - 10 * 86_400, "anthropic", "claude-x", 777, 777, 0, 0, Some("botA")),
        ];
        let rows = aggregate_bot_records(&records, "botA", now - 7 * 86_400);
        assert_eq!(rows.len(), 2);
        // Biggest first: the antigravity row (1200 total) leads.
        assert_eq!(rows[0].model, "gemini-x");
        assert_eq!(rows[0].turns, 1);
        let claude = &rows[1];
        assert_eq!(claude.model, "claude-x");
        assert_eq!(claude.input_tokens, 200);
        assert_eq!(claude.output_tokens, 100);
        assert_eq!(claude.cache_read_tokens, 400);
        assert_eq!(claude.turns, 2);
        // BotB sees only its own row.
        let rows_b = aggregate_bot_records(&records, "botB", now - 7 * 86_400);
        assert_eq!(rows_b.len(), 1);
        assert_eq!(rows_b[0].input_tokens, 999_999);
        // A bot with no records gets an empty vec, not an error.
        assert!(aggregate_bot_records(&records, "botC", 0).is_empty());
        assert!(aggregate_bot_records(&[], "botA", 0).is_empty());
    }

    #[test]
    fn cache_share_follows_each_providers_accounting() {
        // Anthropic: input EXCLUDES cache tokens → the prompt total
        // is input + read + write; 300 of 400 prompt tokens cached.
        assert!((cache_share("anthropic", 100, 300, 0) - 0.75).abs() < 1e-9);
        assert!((cache_share("claude-oauth", 100, 300, 0) - 0.75).abs() < 1e-9);
        // OpenAI-family: input already INCLUDES the 100 cache reads.
        assert!((cache_share("openai", 400, 100, 0) - 0.25).abs() < 1e-9);
        assert!((cache_share("antigravity", 400, 100, 0) - 0.25).abs() < 1e-9);
        // Degenerate rows never divide by zero or invent a share.
        assert_eq!(cache_share("openai", 0, 0, 0), 0.0);
        assert_eq!(cache_share("anthropic", 0, 0, 0), 0.0);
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
