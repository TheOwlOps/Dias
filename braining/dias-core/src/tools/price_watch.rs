//! Deal Watcher — durable per-bot price watches (`price_watch`).
//!
//! A watch tracks one product URL. The bot creates it with the
//! `price_watch` tool (optional target price, optional note); the
//! server's background checker (see `crate::server::price_watcher`,
//! riding the cron scheduler's tick) re-reads the page on an
//! interval, extracts the current price deterministically from the
//! page (structured data first, visible price text second — never
//! a model call, never a guess), and appends it to the watch's
//! bounded price history.
//!
//! When the price drops below the watch's target — or drops at
//! all when no target was set — the checker records a durable
//! [`PriceAlert`] in the same store. The same check also reads
//! the page's stock status (structured availability data first,
//! visible stock text second — again never a guess): a watch
//! whose last known status was out of stock and is now in stock
//! records a durable [`RestockEvent`] instead. Alerts are the owner-visible
//! surface: they are served by `GET /api/bots/{id}/price-watches`
//! (the Initiative/park-questions pattern of a durable record the
//! owner reads on an existing authenticated surface) and listed by
//! the tool itself, so the bot can report the drop in conversation.
//! Alerts are deliberately NOT gated behind the Initiative
//! switch: a price watch is an explicit owner-requested watch, not
//! proactive speculation, so the OFF-by-default Initiative gate
//! would silently swallow drops the owner asked to hear about.
//!
//! HARD BOUNDARY: Deal Watcher only OBSERVES and REPORTS. There is
//! no purchase path anywhere in this module — no checkout, no
//! order, no payment classification change. A drop produces a
//! record and a log line, nothing else.
//!
//! Per-bot isolation is the standing rule: a watch belongs to the
//! bot that created it, identity comes from the turn context
//! (`session_scope::context_bot_id`), and a `bot_id` argument is
//! never read — the tool schema does not even declare one, so a
//! model-supplied id cannot widen or shift ownership. Listing,
//! removing, checking and alert reads are all scoped to the
//! caller's own bot; a watch id belonging to another bot answers
//! exactly like a watch that does not exist.
//!
//! Store: `$DIAS_HOME/price_watches.json`
//! `{ "watches": [PriceWatch...], "alerts": [PriceAlert...],
//!    "restocks": [RestockEvent...] }` —
//! one global file with a `bot_id` on every record (the cron
//! store's shape), every read-modify-write serialized on a
//! process-wide lock (the goals/cron store-race discipline).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use async_trait::async_trait;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::http::fetch_url;
use super::web::fetch_looks_walled;
use super::{Tool, ToolError};
use crate::server::state::dias_home_dir;

/// Maximum watches one bot may keep at once.
pub const MAX_WATCHES_PER_BOT: usize = 20;
/// Price points kept per watch (newest last); older ones drop off.
pub const MAX_HISTORY_PER_WATCH: usize = 50;
/// Alerts kept per bot (newest last); older ones drop off.
pub const MAX_ALERTS_PER_BOT: usize = 100;
/// Longest note kept on a watch.
pub const MAX_NOTE_CHARS: usize = 300;
/// Longest URL accepted for a watch.
pub const MAX_URL_CHARS: usize = 2_000;
/// Background check interval: a watch is due again one hour after
/// its last check (success or failure — a dead URL must not be
/// hammered every tick).
pub const CHECK_INTERVAL_SECS: i64 = 3_600;
/// Fetch timeout for one price check.
const FETCH_TIMEOUT_SECS: u64 = 20;

static ID_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Serializes every load→mutate→save cycle on the store: the tool,
/// the background checker and the owner routes are concurrent
/// writers on one file, and unlocked writers would each load the
/// same snapshot and silently drop each other's records.
static STORE_LOCK: Mutex<()> = Mutex::new(());

fn store_lock() -> std::sync::MutexGuard<'static, ()> {
    STORE_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

fn now_secs() -> i64 {
    crate::server::state::now_epoch()
}

fn new_id(prefix: &str, now: i64) -> String {
    let n = ID_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}_{now}_{}_{n}", std::process::id())
}

// ---------------------------------------------------------------------------
// Data model
// ---------------------------------------------------------------------------

/// One observed price, appended to a watch's history on every
/// successful check.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PricePoint {
    pub at: i64,
    pub price: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub currency: Option<String>,
}

/// A page's stock status as read from merchant evidence (see
/// [`extract_stock`]). Absence of evidence is `None` on the
/// watch, never a guessed status.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StockStatus {
    InStock,
    OutOfStock,
}

/// One durable price watch.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PriceWatch {
    pub id: String,
    pub bot_id: String,
    pub url: String,
    /// The owner's target: alert when the price drops to or below
    /// it. `None` = alert on any drop.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_price: Option<f64>,
    #[serde(default)]
    pub note: String,
    pub created_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_checked_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_price: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_currency: Option<String>,
    /// `pending` (never checked) | `ok` | `error`.
    #[serde(default = "default_status")]
    pub last_status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    /// The price the most recent alert fired at — the dedupe
    /// anchor: the same price never alerts twice, a further drop
    /// alerts again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_alerted_price: Option<f64>,
    /// The stock status read on the most recent check that
    /// carried stock evidence. A check with no evidence leaves
    /// this untouched, so an out→(no evidence)→in sequence still
    /// counts as a restock transition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_stock: Option<StockStatus>,
    #[serde(default)]
    pub history: Vec<PricePoint>,
}

fn default_status() -> String {
    "pending".to_string()
}

/// One owner-visible price-drop record. Created ONLY by a recorded
/// check that crossed the watch's alert rule; never by the tool's
/// create path (the first observation is a baseline, exactly like
/// the web-change watcher's first check never fires).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PriceAlert {
    pub id: String,
    pub watch_id: String,
    pub bot_id: String,
    pub url: String,
    #[serde(default)]
    pub note: String,
    /// Price before the drop (`None` when the first non-baseline
    /// observation was already below target — impossible today
    /// because the baseline never alerts, kept for shape stability).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_price: Option<f64>,
    pub new_price: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_price: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub currency: Option<String>,
    pub created_at: i64,
    #[serde(default)]
    pub seen: bool,
}

/// One owner-visible restock record. Created ONLY by a recorded
/// check that observed the out-of-stock → in-stock transition;
/// never by the baseline observation (which only sets state).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RestockEvent {
    pub id: String,
    pub watch_id: String,
    pub bot_id: String,
    pub url: String,
    #[serde(default)]
    pub note: String,
    /// The price observed on the check that saw the item back in
    /// stock (`None` only for records written without one).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub price: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub currency: Option<String>,
    pub created_at: i64,
    #[serde(default)]
    pub seen: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PriceWatchStore {
    #[serde(default)]
    pub watches: Vec<PriceWatch>,
    #[serde(default)]
    pub alerts: Vec<PriceAlert>,
    #[serde(default)]
    pub restocks: Vec<RestockEvent>,
}

// ---------------------------------------------------------------------------
// Store I/O
// ---------------------------------------------------------------------------

pub fn store_path(home: &Path) -> PathBuf {
    home.join("price_watches.json")
}

pub fn watches_path() -> PathBuf {
    store_path(&dias_home_dir())
}

pub fn load_store_at(home: &Path) -> PriceWatchStore {
    std::fs::read_to_string(store_path(home))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_store_at(home: &Path, store: &PriceWatchStore) -> Result<(), ToolError> {
    std::fs::create_dir_all(home)?;
    let body = serde_json::to_string_pretty(store)
        .map_err(|e| ToolError::Other(format!("price watch encode: {e}")))?;
    // Temp file + rename, like the other DIAS_HOME JSON stores: a
    // crash mid-write never leaves a torn store behind.
    let tmp = home.join("price_watches.json.tmp");
    std::fs::write(&tmp, body)?;
    std::fs::rename(&tmp, store_path(home))?;
    Ok(())
}

/// Run one serialized load→mutate→save cycle. The closure returns
/// whether anything changed (no change = no write) plus its result.
fn mutate_store_at<T>(
    home: &Path,
    f: impl FnOnce(&mut PriceWatchStore) -> Result<(bool, T), ToolError>,
) -> Result<T, ToolError> {
    let _guard = store_lock();
    let mut store = load_store_at(home);
    let (changed, out) = f(&mut store)?;
    if changed {
        save_store_at(home, &store)?;
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Pure store operations (path-injected, unit-testable)
// ---------------------------------------------------------------------------

/// Validate a watch URL: http(s) only, with a host. The fetch-time
/// SSRF guard still applies on every check — this is the cheap
/// argument check, not the network policy.
pub fn validate_watch_url(url: &str) -> Result<String, ToolError> {
    let url = url.trim();
    if url.is_empty() {
        return Err(ToolError::InvalidArgs("url is empty".to_string()));
    }
    if url.chars().count() > MAX_URL_CHARS {
        return Err(ToolError::InvalidArgs(format!(
            "url is too long (max {MAX_URL_CHARS} chars)"
        )));
    }
    let parsed: reqwest::Url = url
        .parse()
        .map_err(|e| ToolError::InvalidArgs(format!("invalid URL '{url}': {e}")))?;
    match parsed.scheme() {
        "http" | "https" => {}
        other => {
            return Err(ToolError::InvalidArgs(format!(
                "URL scheme '{other}' is not allowed (only http/https)"
            )))
        }
    }
    if parsed.host_str().is_none() {
        return Err(ToolError::InvalidArgs("URL has no host".to_string()));
    }
    Ok(url.to_string())
}

pub fn create_watch_at(
    home: &Path,
    bot_id: &str,
    url: &str,
    target_price: Option<f64>,
    note: &str,
    now: i64,
) -> Result<PriceWatch, ToolError> {
    let url = validate_watch_url(url)?;
    if let Some(t) = target_price {
        if !t.is_finite() || t <= 0.0 {
            return Err(ToolError::InvalidArgs(
                "target_price must be a positive number".to_string(),
            ));
        }
    }
    let note: String = note.trim().chars().take(MAX_NOTE_CHARS).collect();
    mutate_store_at(home, |store| {
        if store.watches.iter().filter(|w| w.bot_id == bot_id).count() >= MAX_WATCHES_PER_BOT {
            return Err(ToolError::Other(format!(
                "this bot already has {MAX_WATCHES_PER_BOT} price watches — \
                 remove one with price_watch (action \"remove\") before adding another"
            )));
        }
        if let Some(existing) = store
            .watches
            .iter()
            .find(|w| w.bot_id == bot_id && w.url == url)
        {
            return Err(ToolError::Other(format!(
                "this bot already watches that URL (watch {}) — remove it first if you want to change the target",
                existing.id
            )));
        }
        let watch = PriceWatch {
            id: new_id("watch", now),
            bot_id: bot_id.to_string(),
            url,
            target_price,
            note,
            created_at: now,
            last_checked_at: None,
            last_price: None,
            last_currency: None,
            last_status: "pending".to_string(),
            last_error: None,
            last_alerted_price: None,
            last_stock: None,
            history: Vec::new(),
        };
        store.watches.push(watch.clone());
        Ok((true, watch))
    })
}

pub fn list_watches_at(home: &Path, bot_id: &str) -> Vec<PriceWatch> {
    load_store_at(home)
        .watches
        .into_iter()
        .filter(|w| w.bot_id == bot_id)
        .collect()
}

pub fn list_alerts_at(home: &Path, bot_id: &str) -> Vec<PriceAlert> {
    load_store_at(home)
        .alerts
        .into_iter()
        .filter(|a| a.bot_id == bot_id)
        .collect()
}

pub fn list_restocks_at(home: &Path, bot_id: &str) -> Vec<RestockEvent> {
    load_store_at(home)
        .restocks
        .into_iter()
        .filter(|r| r.bot_id == bot_id)
        .collect()
}

/// Remove one of the bot's own watches. A watch id owned by
/// another bot answers `false`, exactly like an unknown id — the
/// existence of another bot's watch is not disclosed.
pub fn remove_watch_at(home: &Path, bot_id: &str, watch_id: &str) -> Result<bool, ToolError> {
    mutate_store_at(home, |store| {
        let before = store.watches.len();
        store
            .watches
            .retain(|w| !(w.id == watch_id && w.bot_id == bot_id));
        Ok((store.watches.len() != before, store.watches.len() != before))
    })
}

/// Remove every watch + alert of a bot (bot-deletion cleanup, the
/// cron purge pattern). Returns how many watches were removed.
pub fn remove_watches_for_bot_at(home: &Path, bot_id: &str) -> Result<usize, ToolError> {
    mutate_store_at(home, |store| {
        let before = store.watches.len();
        store.watches.retain(|w| w.bot_id != bot_id);
        store.alerts.retain(|a| a.bot_id != bot_id);
        store.restocks.retain(|r| r.bot_id != bot_id);
        let removed = before - store.watches.len();
        Ok((removed > 0, removed))
    })
}

/// Mark one of the bot's owner-visible records seen (owner
/// surface): a price alert OR a restock event — record ids are
/// unique across the whole store, so one id names at most one
/// record. Returns whether a matching unseen record existed.
pub fn mark_alert_seen_at(home: &Path, bot_id: &str, alert_id: &str) -> Result<bool, ToolError> {
    mutate_store_at(home, |store| {
        let mut changed = false;
        for a in store.alerts.iter_mut() {
            if a.id == alert_id && a.bot_id == bot_id && !a.seen {
                a.seen = true;
                changed = true;
            }
        }
        for r in store.restocks.iter_mut() {
            if r.id == alert_id && r.bot_id == bot_id && !r.seen {
                r.seen = true;
                changed = true;
            }
        }
        Ok((changed, changed))
    })
}

/// Whether a watch is due for a background check at `now`.
pub fn watch_is_due(watch: &PriceWatch, now: i64) -> bool {
    match watch.last_checked_at {
        None => true,
        Some(t) => now - t >= CHECK_INTERVAL_SECS,
    }
}

/// Every watch due at `now`, across all bots (the background
/// checker's work list).
pub fn due_watches_at(home: &Path, now: i64) -> Vec<PriceWatch> {
    load_store_at(home)
        .watches
        .into_iter()
        .filter(|w| watch_is_due(w, now))
        .collect()
}

/// The alert rule, pure: given the previous observed price, the
/// watch's target, the price the last alert fired at, and the new
/// price — does this observation alert?
///
/// - Target set: the new price is at or below target AND it is a
///   fresh crossing (previous price was above target, or there is
///   no previous price) OR a further drop below the last alerted
///   price. The same at/below-target price never alerts twice.
/// - No target: the new price is strictly below the previous
///   price, and not the price already alerted at.
pub fn should_alert(
    target: Option<f64>,
    prev: Option<f64>,
    last_alerted: Option<f64>,
    new_price: f64,
) -> bool {
    if last_alerted == Some(new_price) {
        return false;
    }
    match target {
        Some(t) => {
            if new_price > t {
                return false;
            }
            match prev {
                None => true,
                Some(p) if p > t => true,
                Some(_) => last_alerted.map(|a| new_price < a).unwrap_or(false),
            }
        }
        None => match prev {
            Some(p) => new_price < p,
            None => false,
        },
    }
}

/// Whole-percent drop from `old_price` to `new_price`, rounded —
/// the one arithmetic every deal surface (proactive alert text,
/// the tool's bot-facing alert JSON, the desktop Deal Watcher)
/// agrees on. `None` when there is no usable drop to state: no
/// previous price, a non-positive previous price, or the new
/// price is not actually lower.
pub fn drop_pct(old_price: f64, new_price: f64) -> Option<i64> {
    if old_price > 0.0 && new_price < old_price {
        Some(((old_price - new_price) / old_price * 100.0).round() as i64)
    } else {
        None
    }
}

/// What one recorded check produced: a price-drop alert, a
/// restock event, both, or neither.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CheckOutcome {
    pub price_alert: Option<PriceAlert>,
    pub restock: Option<RestockEvent>,
}

/// Record one successful check: append the price point, move the
/// watch's last-price state, and create an alert when the rule
/// fires. `baseline = true` is the create-time first observation:
/// it sets the starting price and NEVER alerts (the web-change
/// watcher's first-check discipline).
pub fn record_check_at(
    home: &Path,
    watch_id: &str,
    price: f64,
    currency: Option<String>,
    now: i64,
    baseline: bool,
) -> Result<Option<PriceAlert>, ToolError> {
    Ok(record_check_stock_at(home, watch_id, price, currency, None, now, baseline)?.price_alert)
}

/// Record one successful check that also carried a stock
/// reading. Everything [`record_check_at`] does, plus the stock
/// transition rule:
///
/// - `stock = Some(..)` moves `last_stock`; `stock = None` (the
///   page carried no stock evidence) leaves it untouched, so an
///   out → no-evidence → in sequence still transitions.
/// - A [`RestockEvent`] fires only on a real transition —
///   previous known status `OutOfStock`, this reading `InStock`,
///   and not the baseline observation (the baseline only sets
///   state, exactly like it never price-alerts).
#[allow(clippy::too_many_arguments)]
pub fn record_check_stock_at(
    home: &Path,
    watch_id: &str,
    price: f64,
    currency: Option<String>,
    stock: Option<StockStatus>,
    now: i64,
    baseline: bool,
) -> Result<CheckOutcome, ToolError> {
    mutate_store_at(home, |store| {
        let Some(idx) = store.watches.iter().position(|w| w.id == watch_id) else {
            return Ok((false, CheckOutcome::default()));
        };
        let prev = store.watches[idx].last_price;
        let prev_stock = store.watches[idx].last_stock;
        let alert = {
            let w = &store.watches[idx];
            if !baseline && should_alert(w.target_price, prev, w.last_alerted_price, price) {
                Some(PriceAlert {
                    id: new_id("alert", now),
                    watch_id: w.id.clone(),
                    bot_id: w.bot_id.clone(),
                    url: w.url.clone(),
                    note: w.note.clone(),
                    old_price: prev,
                    new_price: price,
                    target_price: w.target_price,
                    currency: currency.clone().or_else(|| w.last_currency.clone()),
                    created_at: now,
                    seen: false,
                })
            } else {
                None
            }
        };
        let restock = {
            let w = &store.watches[idx];
            if !baseline
                && prev_stock == Some(StockStatus::OutOfStock)
                && stock == Some(StockStatus::InStock)
            {
                Some(RestockEvent {
                    id: new_id("restock", now),
                    watch_id: w.id.clone(),
                    bot_id: w.bot_id.clone(),
                    url: w.url.clone(),
                    note: w.note.clone(),
                    price: Some(price),
                    currency: currency.clone().or_else(|| w.last_currency.clone()),
                    created_at: now,
                    seen: false,
                })
            } else {
                None
            }
        };
        let w = &mut store.watches[idx];
        w.history.push(PricePoint {
            at: now,
            price,
            currency: currency.clone(),
        });
        let excess = w.history.len().saturating_sub(MAX_HISTORY_PER_WATCH);
        if excess > 0 {
            w.history.drain(..excess);
        }
        w.last_price = Some(price);
        if currency.is_some() {
            w.last_currency = currency;
        }
        if stock.is_some() {
            w.last_stock = stock;
        }
        w.last_checked_at = Some(now);
        w.last_status = "ok".to_string();
        w.last_error = None;
        if alert.is_some() {
            w.last_alerted_price = Some(price);
        }
        if let Some(a) = &alert {
            let bot_id = a.bot_id.clone();
            store.alerts.push(a.clone());
            // Keep only the newest MAX_ALERTS_PER_BOT for this bot.
            let count = store.alerts.iter().filter(|x| x.bot_id == bot_id).count();
            if count > MAX_ALERTS_PER_BOT {
                let mut to_drop = count - MAX_ALERTS_PER_BOT;
                store.alerts.retain(|x| {
                    if x.bot_id == bot_id && to_drop > 0 {
                        to_drop -= 1;
                        false
                    } else {
                        true
                    }
                });
            }
        }
        if let Some(r) = &restock {
            let bot_id = r.bot_id.clone();
            store.restocks.push(r.clone());
            // Restocks are capped per bot at the same bound as
            // alerts but counted separately: a burst of price
            // alerts must not evict restock records (and vice
            // versa) — they are different owner signals.
            let count = store.restocks.iter().filter(|x| x.bot_id == bot_id).count();
            if count > MAX_ALERTS_PER_BOT {
                let mut to_drop = count - MAX_ALERTS_PER_BOT;
                store.restocks.retain(|x| {
                    if x.bot_id == bot_id && to_drop > 0 {
                        to_drop -= 1;
                        false
                    } else {
                        true
                    }
                });
            }
        }
        Ok((true, CheckOutcome { price_alert: alert, restock }))
    })
}

/// Record one failed check: the watch keeps its last known price,
/// the failure is stamped on it, and the check clock still
/// advances so a dead URL is retried on the interval, not on
/// every tick.
pub fn record_error_at(
    home: &Path,
    watch_id: &str,
    error: &str,
    now: i64,
) -> Result<(), ToolError> {
    mutate_store_at(home, |store| {
        let Some(w) = store.watches.iter_mut().find(|w| w.id == watch_id) else {
            return Ok((false, ()));
        };
        w.last_checked_at = Some(now);
        w.last_status = "error".to_string();
        w.last_error = Some(error.chars().take(300).collect());
        Ok((true, ()))
    })
}

// ---------------------------------------------------------------------------
// Price extraction (deterministic — no model call)
// ---------------------------------------------------------------------------

/// Parse a price-shaped number: handles `1,299.00` (US),
/// `1.299.000` (dot thousands), `1 299,00` / `1299,50` (comma
/// decimal) and plain integers. Returns `None` for anything that
/// is not a single positive number.
pub fn parse_price_number(raw: &str) -> Option<f64> {
    let s: String = raw
        .trim()
        .chars()
        .filter(|c| c.is_ascii_digit() || matches!(c, '.' | ',' | ' ' | '\u{a0}'))
        .collect();
    let s = s.trim().replace([' ', '\u{a0}'], "");
    if s.is_empty() || !s.chars().any(|c| c.is_ascii_digit()) {
        return None;
    }
    let normalized: String = match (s.rfind('.'), s.rfind(',')) {
        (Some(d), Some(c)) if c > d => {
            // 1.299,00 — dot thousands, comma decimal.
            s.replace('.', "").replace(',', ".")
        }
        (Some(d), Some(c)) if d > c => {
            // 1,299.00 — comma thousands, dot decimal.
            s.replace(',', "")
        }
        (None, Some(_)) => {
            // Comma only: thousands groups (1,299 / 1,299,000) or a
            // decimal comma (1299,50 / 12,5).
            let parts: Vec<&str> = s.split(',').collect();
            if parts.len() > 1
                && parts[0].len() <= 3
                && parts[1..].iter().all(|p| p.len() == 3)
            {
                s.replace(',', "")
            } else {
                s.replace(',', ".")
            }
        }
        (Some(_), None) => {
            // Dot only: thousands groups (1.299.000) or a decimal
            // dot (1299.00). A single dot followed by exactly 3
            // digits with a 1–3 digit head is thousands (1.299).
            let parts: Vec<&str> = s.split('.').collect();
            if parts.len() > 1
                && parts[0].len() <= 3
                && parts[1..].iter().all(|p| p.len() == 3)
            {
                s.replace('.', "")
            } else {
                s.clone()
            }
        }
        _ => s.clone(),
    };
    let v: f64 = normalized.parse().ok()?;
    if v.is_finite() && v > 0.0 {
        Some(v)
    } else {
        None
    }
}

fn currency_from_symbol(sym: &str) -> Option<String> {
    match sym {
        "$" => Some("USD".to_string()),
        "€" => Some("EUR".to_string()),
        "£" => Some("GBP".to_string()),
        "¥" => Some("JPY".to_string()),
        "₫" | "đ" | "VNĐ" | "VND" => Some("VND".to_string()),
        "USD" | "EUR" | "GBP" | "JPY" | "AUD" | "CAD" => Some(sym.to_string()),
        _ => None,
    }
}

/// Extract a page's price from its raw HTML and its converted
/// text, in evidence order: structured data (JSON-LD `price`,
/// OpenGraph/product meta, `itemprop="price"`, `data-price`)
/// first — it is the merchant's own machine-readable price — then
/// the first currency-annotated amount in the visible text.
/// Returns `(price, currency)`; `None` when the page carries no
/// readable price (an honest no-price, never a guess).
pub fn extract_price(html: &str, text: &str) -> Option<(f64, Option<String>)> {
    use std::sync::LazyLock;
    static PRICE_CURRENCY_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)"priceCurrency"\s*:\s*"([A-Z]{3})""#).expect("hardcoded regex")
    });
    static OG_CURRENCY_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"(?is)(?:property|name)="(?:og:price:currency|product:price:currency)"[^>]*content="([A-Z]{3})""#,
        )
        .expect("hardcoded regex")
    });
    static STRUCTURED_RES: LazyLock<Vec<Regex>> = LazyLock::new(|| {
        [
            r#"(?i)"(?:price|lowPrice)"\s*:\s*"?([\d][\d.,\s]*\d|[\d])"?"#,
            r#"(?is)(?:property|name)="(?:og:price:amount|product:price:amount)"[^>]*content="([\d][\d.,]*)""#,
            r#"(?is)content="([\d][\d.,]*)"[^>]*(?:property|name)="(?:og:price:amount|product:price:amount)""#,
            r#"(?is)itemprop="price"[^>]*content="([\d][\d.,]*)""#,
            r#"(?is)data-price="([\d][\d.,]*)""#,
        ]
        .iter()
        .map(|p| Regex::new(p).expect("hardcoded regex"))
        .collect()
    });
    static ITEMPROP_TEXT_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?is)itemprop="price"[^>]*>([^<]+)<"#).expect("hardcoded regex")
    });
    static SYMBOL_FIRST_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"([$€£¥₫])\s*([\d][\d.,\s]*\d|[\d])").expect("hardcoded regex")
    });
    static CODE_AFTER_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"([\d][\d.,\s]*\d|[\d])\s*(₫|VNĐ|VND|USD|EUR|GBP|JPY|AUD|CAD|đ)")
            .expect("hardcoded regex")
    });

    // Currency declared alongside structured data, when present.
    let declared_currency = PRICE_CURRENCY_RE
        .captures(html)
        .map(|c| c[1].to_string())
        .or_else(|| OG_CURRENCY_RE.captures(html).map(|c| c[1].to_string()));

    for re in STRUCTURED_RES.iter() {
        if let Some(cap) = re.captures(html) {
            if let Some(price) = parse_price_number(&cap[1]) {
                return Some((price, declared_currency.clone()));
            }
        }
    }
    // itemprop price as element text: <span itemprop="price">$42.00</span>
    if let Some(cap) = ITEMPROP_TEXT_RE.captures(html) {
        if let Some(price) = parse_price_number(&cap[1]) {
            return Some((price, declared_currency.clone()));
        }
    }

    // Visible-text fallback: the first currency-annotated amount.
    if let Some(cap) = SYMBOL_FIRST_RE.captures(text) {
        if let Some(price) = parse_price_number(&cap[2]) {
            return Some((price, currency_from_symbol(&cap[1])));
        }
    }
    // No trailing boundary: the symbol forms (₫) are not word
    // characters, so a \b after them never matches at end of text.
    if let Some(cap) = CODE_AFTER_RE.captures(text) {
        if let Some(price) = parse_price_number(&cap[1]) {
            return Some((price, currency_from_symbol(&cap[2])));
        }
    }
    None
}

/// Classify one structured availability value: a schema.org URL
/// (`https://schema.org/OutOfStock`), a bare token (`InStock`),
/// or a plain phrase (`in stock`). `PreOrder` / `BackOrder` are
/// deliberately NOT classified — neither in nor out of stock —
/// so an ambiguous value yields no evidence instead of a guess.
fn classify_availability(raw: &str) -> Option<StockStatus> {
    let norm: String = raw
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect();
    if norm.contains("preorder") || norm.contains("backorder") {
        return None;
    }
    if norm.contains("outofstock") || norm.contains("soldout") || norm.contains("discontinued") {
        return Some(StockStatus::OutOfStock);
    }
    if norm.contains("instock") {
        return Some(StockStatus::InStock);
    }
    None
}

/// Extract a page's stock status from its raw HTML and its
/// converted text, in evidence order: structured availability
/// (JSON-LD `availability`, `itemprop="availability"`, the
/// `product:availability` meta) first — the merchant's own
/// machine-readable claim — then visible stock text. Returns
/// `None` when the evidence is absent, ambiguous (PreOrder /
/// BackOrder), or contradictory (visible text claims both in
/// and out of stock): no evidence is never read as a status.
pub fn extract_stock(html: &str, text: &str) -> Option<StockStatus> {
    let structured_patterns: &[&str] = &[
        // JSON-LD: "availability": "https://schema.org/InStock"
        r#"(?i)"availability"\s*:\s*"([^"]+)""#,
        // Schema.org microdata link/meta.
        r#"(?is)itemprop="availability"[^>]*(?:href|content)="([^"]+)""#,
        // OpenGraph product meta, either attribute order.
        r#"(?is)(?:property|name)="product:availability"[^>]*content="([^"]*)""#,
        r#"(?is)content="([^"]*)"[^>]*(?:property|name)="product:availability""#,
    ];
    for pat in structured_patterns {
        let re = Regex::new(pat).expect("hardcoded regex");
        for cap in re.captures_iter(html) {
            if let Some(status) = classify_availability(&cap[1]) {
                return Some(status);
            }
        }
    }

    // Visible-text fallback: stock phrases in the page's own
    // words (English + Vietnamese storefronts). Both sides
    // matching is a contradiction (e.g. a related-products rail
    // saying "in stock" beside a sold-out main item) — that is
    // no evidence, not a coin flip.
    let lower = text.to_lowercase();
    const OUT_PHRASES: &[&str] = &[
        "out of stock",
        "not in stock",
        "sold out",
        "không còn hàng",
        "hết hàng",
        "tạm hết hàng",
        "currently unavailable",
    ];
    const IN_PHRASES: &[&str] = &[
        "in stock",
        "còn hàng",
        "add to cart",
        "add to basket",
        "buy now",
        "mua ngay",
    ];
    let has_out = OUT_PHRASES.iter().any(|p| lower.contains(p));
    // Mask matched out-of-stock phrases before checking in-stock phrases so
    // negations like "not in stock" / "không còn hàng" don't self-match
    // "in stock" / "còn hàng". Genuine contradictions still yield None.
    let mut for_in = lower;
    if has_out {
        for p in OUT_PHRASES {
            for_in = for_in.replace(p, " ");
        }
    }
    let has_in = IN_PHRASES.iter().any(|p| for_in.contains(p));
    match (has_in, has_out) {
        (true, false) => Some(StockStatus::InStock),
        (false, true) => Some(StockStatus::OutOfStock),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Fetching one price (the scrape pipeline's static path)
// ---------------------------------------------------------------------------

/// Fetch one product page and extract its price. Uses the same
/// SSRF-guarded fetcher and HTML→Markdown conversion as
/// `web_scrape` / the web-change watcher — no new scraper, no
/// browser escalation (a background check has no calling bot whose
/// browser it could borrow; a wall is an honest failed check).
/// Thin wrapper over [`fetch_reading`] for callers that only
/// need the price.
pub async fn fetch_price(url: &str) -> Result<(f64, Option<String>), String> {
    fetch_reading(url).await.map(|(price, currency, _)| (price, currency))
}

/// Fetch one product page ONCE and extract both its price and
/// its stock status from the same body — a check never fetches
/// twice. The stock status is `None` when the page carries no
/// readable stock evidence; the price stays mandatory (a page
/// with no readable price is a failed check, as before).
pub async fn fetch_reading(
    url: &str,
) -> Result<(f64, Option<String>, Option<StockStatus>), String> {
    // robots.txt discipline, mirroring fetch_watch_content: a
    // Disallow covering this path means do not fetch at all.
    if let Some(origin) = super::crawl::origin_of(url) {
        let robots_url = format!("{origin}/robots.txt");
        if let Ok(r) = fetch_url("GET", &robots_url, &HashMap::new(), None, FETCH_TIMEOUT_SECS).await {
            if (200..300).contains(&r.status)
                && !super::crawl::Robots::parse(&r.body).allowed(url)
            {
                return Err(format!("robots.txt at {origin} disallows watching {url}"));
            }
        }
    }
    let fetched = fetch_url("GET", url, &HashMap::new(), None, FETCH_TIMEOUT_SECS)
        .await
        .map_err(|e| format!("fetch failed: {e}"))?;
    if fetched.status == 401 || fetched.status == 403 {
        return Err(format!(
            "fetch refused with status {} (possible bot wall)",
            fetched.status
        ));
    }
    if !(200..300).contains(&fetched.status) {
        return Err(format!("fetch returned status {}", fetched.status));
    }
    let markdown = super::scrape::html_to_markdown(&fetched.body, &fetched.final_url, true);
    if fetch_looks_walled(fetched.status, &fetched.body, markdown.chars().count()) {
        return Err(
            "page looks like a JavaScript shell or bot wall; the static fetch cannot read it"
                .to_string(),
        );
    }
    let (price, currency) = extract_price(&fetched.body, &markdown)
        .ok_or_else(|| "no readable price found on the page".to_string())?;
    let stock = extract_stock(&fetched.body, &markdown);
    Ok((price, currency, stock))
}

/// Run one check of one watch against an already-fetched price
/// result and record the outcome. Split from the fetch so the
/// record/alert path is testable with fixture prices.
pub fn apply_check_result_at(
    home: &Path,
    watch_id: &str,
    result: Result<(f64, Option<String>), String>,
    now: i64,
) -> Result<Option<PriceAlert>, ToolError> {
    match result {
        Ok((price, currency)) => record_check_at(home, watch_id, price, currency, now, false),
        Err(e) => {
            record_error_at(home, watch_id, &e, now)?;
            Ok(None)
        }
    }
}

/// Run one check of one watch against an already-fetched reading
/// (price + stock from the same fetch) and record the outcome —
/// the stock-aware sibling of [`apply_check_result_at`].
pub fn apply_reading_result_at(
    home: &Path,
    watch_id: &str,
    result: Result<(f64, Option<String>, Option<StockStatus>), String>,
    now: i64,
) -> Result<CheckOutcome, ToolError> {
    match result {
        Ok((price, currency, stock)) => {
            record_check_stock_at(home, watch_id, price, currency, stock, now, false)
        }
        Err(e) => {
            record_error_at(home, watch_id, &e, now)?;
            Ok(CheckOutcome::default())
        }
    }
}

// ---------------------------------------------------------------------------
// Views
// ---------------------------------------------------------------------------

pub fn watch_json(w: &PriceWatch) -> Value {
    let mut v = serde_json::json!({
        "id": w.id,
        "bot_id": w.bot_id,
        "url": w.url,
        "note": w.note,
        "created_at": w.created_at,
        "last_checked_at": w.last_checked_at,
        "last_price": w.last_price,
        "last_currency": w.last_currency,
        // "in_stock" | "out_of_stock" | null (no stock evidence
        // read yet) — the StockStatus serde names.
        "last_stock": w.last_stock,
        "last_status": w.last_status,
        "last_error": w.last_error,
        "history": w.history.iter().map(|p| serde_json::json!({
            "at": p.at, "price": p.price, "currency": p.currency,
        })).collect::<Vec<_>>(),
    });
    if let Some(t) = w.target_price {
        v["target_price"] = serde_json::json!(t);
    }
    v
}

pub fn alert_json(a: &PriceAlert) -> Value {
    serde_json::json!({
        "id": a.id,
        "watch_id": a.watch_id,
        "bot_id": a.bot_id,
        "url": a.url,
        "note": a.note,
        "old_price": a.old_price,
        "new_price": a.new_price,
        // Bot-facing percent drop, same arithmetic as the owner
        // surfaces (see `drop_pct`); null when not calculable.
        "drop_pct": a.old_price.and_then(|old| drop_pct(old, a.new_price)),
        "target_price": a.target_price,
        "currency": a.currency,
        "created_at": a.created_at,
        "seen": a.seen,
    })
}

pub fn restock_json(r: &RestockEvent) -> Value {
    serde_json::json!({
        "id": r.id,
        "watch_id": r.watch_id,
        "bot_id": r.bot_id,
        "url": r.url,
        "note": r.note,
        "price": r.price,
        "currency": r.currency,
        "created_at": r.created_at,
        "seen": r.seen,
    })
}

// ---------------------------------------------------------------------------
// The tool
// ---------------------------------------------------------------------------

fn current_bot_id() -> Result<String, ToolError> {
    super::session_scope::context_bot_id().ok_or_else(|| {
        ToolError::Other(
            "price_watch only works inside a bot conversation — the watch belongs to the calling bot"
                .to_string(),
        )
    })
}

pub struct PriceWatchTool;

#[async_trait]
impl Tool for PriceWatchTool {
    fn name(&self) -> &str {
        "price_watch"
    }
    fn description(&self) -> &str {
        "Deal Watcher: watch a product page's price and stock for YOUR bot and get told when \
         the price drops or the item comes back in stock. \
         Actions: \"create\" (url, optional target_price, optional note) starts watching a page — \
         Dias re-checks it in the background about hourly, keeps the price history, and records \
         an owner-visible alert when the price drops below target_price (or drops at all when no \
         target is set), plus a restock record when an out-of-stock item is available again. \
         \"list\" shows your watches with their last price + stock status + history, your \
         price-drop alerts and your restock records. \"check_now\" (watch_id) re-reads one of your watches immediately. \
         \"remove\" (watch_id) stops watching. Watches are yours alone: they belong to the bot \
         calling this tool (identity comes from the conversation, never from an argument), and \
         you can only see and remove your own. Deal Watcher only observes and reports — it \
         never buys or orders anything."
    }
    fn schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["create", "list", "check_now", "remove"],
                    "description": "What to do: create a watch, list your watches + alerts, check one watch now, or remove a watch"
                },
                "url": {
                    "type": "string",
                    "description": "Create: the product page URL (http/https)"
                },
                "target_price": {
                    "type": "number",
                    "description": "Create (optional): alert when the price drops to or below this amount, in the page's own currency. Omit to be alerted on any drop."
                },
                "note": {
                    "type": "string",
                    "description": "Create (optional): a short note naming the product, shown on alerts"
                },
                "watch_id": {
                    "type": "string",
                    "description": "check_now / remove: the watch id, from a previous create or list"
                }
            },
            "required": ["action"],
            "additionalProperties": false,
        })
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        // Identity FIRST and only from the turn context. Any
        // `bot_id` in args is never read (the schema does not even
        // declare one): a model-supplied id must not be able to
        // create, list, check or remove another bot's watches.
        let bot_id = current_bot_id()?;
        let home = dias_home_dir();
        let action = args
            .get("action")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArgs("missing required string argument 'action'".to_string()))?;
        match action {
            "create" => {
                let url = super::req_str(&args, "url")?;
                let target = args.get("target_price").and_then(Value::as_f64);
                let note = super::opt_str(&args, "note", "");
                let mut watch = create_watch_at(&home, &bot_id, &url, target, note, now_secs())?;
                // Best-effort baseline: read the current price now
                // so the watch starts from a known price. A failed
                // read never fails the create — the background
                // checker will retry on its interval; the failure
                // is stamped on the watch instead.
                match fetch_reading(&watch.url).await {
                    Ok((price, currency, stock)) => {
                        record_check_stock_at(
                            &home,
                            &watch.id,
                            price,
                            currency,
                            stock,
                            now_secs(),
                            true,
                        )?;
                    }
                    Err(e) => {
                        record_error_at(&home, &watch.id, &e, now_secs())?;
                    }
                }
                if let Some(fresh) = list_watches_at(&home, &bot_id)
                    .into_iter()
                    .find(|w| w.id == watch.id)
                {
                    watch = fresh;
                }
                Ok(serde_json::json!({
                    "created": true,
                    "watch": watch_json(&watch),
                    "note_for_bot": "The watch is active. Dias re-checks it in the background and records an alert for the owner when the price drops, and a restock record when an out-of-stock item comes back. You do not need to poll it.",
                }))
            }
            "list" => {
                let watches = list_watches_at(&home, &bot_id);
                let alerts = list_alerts_at(&home, &bot_id);
                let restocks = list_restocks_at(&home, &bot_id);
                Ok(serde_json::json!({
                    "watches": watches.iter().map(watch_json).collect::<Vec<_>>(),
                    "alerts": alerts.iter().map(alert_json).collect::<Vec<_>>(),
                    "restocks": restocks.iter().map(restock_json).collect::<Vec<_>>(),
                }))
            }
            "check_now" => {
                let watch_id = super::req_str(&args, "watch_id")?;
                // Scope check BEFORE any fetch: another bot's watch
                // id answers exactly like an unknown id.
                let Some(watch) = list_watches_at(&home, &bot_id)
                    .into_iter()
                    .find(|w| w.id == watch_id)
                else {
                    return Err(ToolError::NotFound(format!(
                        "no price watch '{watch_id}' for this bot"
                    )));
                };
                let result = fetch_reading(&watch.url).await;
                let outcome = apply_reading_result_at(&home, &watch.id, result, now_secs())?;
                let fresh = list_watches_at(&home, &bot_id)
                    .into_iter()
                    .find(|w| w.id == watch.id)
                    .unwrap_or(watch);
                let mut out = serde_json::json!({
                    "checked": true,
                    "watch": watch_json(&fresh),
                });
                if let Some(a) = outcome.price_alert {
                    out["alert"] = alert_json(&a);
                }
                if let Some(r) = outcome.restock {
                    out["restock"] = restock_json(&r);
                }
                Ok(out)
            }
            "remove" => {
                let watch_id = super::req_str(&args, "watch_id")?;
                let removed = remove_watch_at(&home, &bot_id, &watch_id)?;
                if !removed {
                    return Err(ToolError::NotFound(format!(
                        "no price watch '{watch_id}' for this bot"
                    )));
                }
                Ok(serde_json::json!({ "removed": true, "watch_id": watch_id }))
            }
            other => Err(ToolError::InvalidArgs(format!(
                "unknown action '{other}' — use create, list, check_now or remove"
            ))),
        }
    }
}

#[cfg(test)]
#[path = "price_watch_tests.rs"]
mod price_watch_tests;
