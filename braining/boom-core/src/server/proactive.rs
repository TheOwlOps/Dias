//! Proactive Messages: the bot speaks FIRST in its own DM with
//! the owner — but only from durable facts, under a ledger.
//!
//! Initiative-lite (see `server::initiative`) is passive: a
//! suggestion card materializes lazily when the owner opens the
//! chat. Proactive Messages is the active counterpart the owner
//! opted into on 2026-11-20: a background poll on the cron tick
//! projects the same class of durable signals (a Goal Runner /
//! long run finished, a run stopped on a park, a park that has
//! waited too long, a failing routine, a routine auto-paused on
//! a stuck source, a price drop, a restock) and APPENDS
//! a short message to the bot's canonical DM session
//! (`botmsg_<bot_id>`), so the owner finds it waiting.
//!
//! Discipline (the reverse of the noisy pattern this replaces):
//!
//! - **Durable ledger.** Every message — sent, deferred or
//!   dropped — is recorded in `$BOOM_HOME/proactive_messages.json`
//!   BEFORE/WITH its delivery. Nothing is ever sent off-ledger,
//!   and the ledger's dedupe keys make a source event produce at
//!   most one proactive message in its life.
//! - **Daily cap.** Capped kinds share one per-bot per-local-day
//!   budget (`daily_cap`, default 5, counting Sent + Deferred).
//!   Park-class kinds (`park_waiting`, `run_stopped_park`) are
//!   exempt: a bot waiting on its owner must never be muted by a
//!   budget spent on routine news.
//! - **Quiet hours.** Inside the bot's Goal Runner quiet window,
//!   capped/news kinds defer to the window's end instead of
//!   landing at 3am; a `park_waiting` that has already waited
//!   ≥600s sends anyway (the owner is the blocker; more silence
//!   helps no one). Deferred entries are RE-VALIDATED against the
//!   live projection before delivery — a signal that vanished
//!   while deferred is dropped, never sent stale.
//! - **Off switches that actually switch off.** A global default
//!   (kv `settings.proactive`, default OFF) plus a per-bot
//!   override on the bot record; the override always wins, and a
//!   Super Agent bot defaults ON through the profile (see
//!   [`effective_enabled`]).
//! - **Secret shield.** Every text is redacted through the shield
//!   before it is appended or ledgered; a bot-authored note that
//!   CONTAINS a tracked secret is refused outright (see
//!   [`send_bot_note_at`]).
//! - **No cross-surface duplicates with Initiative.** A routine
//!   event that already produced an Initiative suggestion (any
//!   status) never also becomes a proactive message, and the
//!   Initiative materializer skips signals this ledger already
//!   sent or deferred (the filter lives in
//!   `routes::initiative`, where both modules are reachable).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use chrono::{TimeZone, Timelike};
use serde::{Deserialize, Serialize};

use super::goal_runner::{self, RunnerConfig};
use super::initiative::{self, SuggestionKind};
use super::park_questions;
use super::shift_reports;
use super::state::{boom_home_dir, now_epoch, AppState, Bot, Storage};
use crate::security::secret_shield::{shield, SecretShield};
use crate::tools::price_watch as pw;

// ---------------------------------------------------------------------------
// Config (kv `settings.proactive`) — the `initiative` pattern.
// ---------------------------------------------------------------------------

fn default_daily_cap() -> u32 {
    5
}

/// The pinned config, stored as JSON under the kv key
/// `settings.proactive`. Absent key = [`ProactiveConfig::default`]:
/// disabled (opt-in), cap 5.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProactiveConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_daily_cap")]
    pub daily_cap: u32,
}

impl Default for ProactiveConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            daily_cap: default_daily_cap(),
        }
    }
}

/// Parse the stored kv value. Returns the config plus whether the
/// stored value was present-but-unusable (bad JSON): unusable
/// values are treated as absent (defaults), mirroring
/// `initiative::config_from_raw`.
pub fn config_from_raw(raw: Option<&str>) -> (ProactiveConfig, bool) {
    let Some(raw) = raw else {
        return (ProactiveConfig::default(), false);
    };
    match serde_json::from_str::<ProactiveConfig>(raw) {
        Ok(mut config) => {
            if config.daily_cap == 0 {
                config.daily_cap = default_daily_cap();
            }
            (config, false)
        }
        _ => (ProactiveConfig::default(), true),
    }
}

/// Whether proactive messages may be sent for `bot`:
///
/// 1. the bot's own override (`Bot::proactive_enabled`) when the
///    owner set one — the owner's explicit word always wins;
/// 2. else `true` when the bot is a Super Agent (the Super package
///    includes proactive messages, see `server::super_agent`);
/// 3. else the global default (`config.enabled`, itself OFF until
///    the owner opts in).
pub fn effective_enabled(config: &ProactiveConfig, bot: &Bot) -> bool {
    if let Some(override_enabled) = bot.proactive_enabled {
        return override_enabled;
    }
    if bot.super_agent == Some(true) {
        return true;
    }
    config.enabled
}

// ---------------------------------------------------------------------------
// Kinds + ledger (`$BOOM_HOME/proactive_messages.json`)
// ---------------------------------------------------------------------------

/// Which durable signal produced a proactive message.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProactiveKind {
    GoalCompleted,
    RunStoppedPark,
    ParkWaiting,
    RoutineFailing,
    RoutineReconnect,
    RoutineSourceStuck,
    PriceAlert,
    RestockAlert,
    BotNote,
}

impl ProactiveKind {
    /// Park-class kinds are exempt from the daily cap: the bot is
    /// blocked on the owner, and muting that behind routine news
    /// would strand the work silently.
    pub fn is_park_class(self) -> bool {
        matches!(self, ProactiveKind::ParkWaiting | ProactiveKind::RunStoppedPark)
    }

    /// Whether one message of this kind spends the daily cap.
    pub fn counts_toward_cap(self) -> bool {
        !self.is_park_class()
    }

    /// Kinds whose deferred delivery must be re-validated against
    /// the live projection (they describe a state of the world
    /// that may have resolved while deferred). `bot_note` (the
    /// bot's own words, still true as a report) and `park_waiting`
    /// (already the re-validation of a standing park) deliver
    /// unconditionally.
    fn needs_revalidation(self) -> bool {
        matches!(
            self,
            ProactiveKind::GoalCompleted
                | ProactiveKind::RunStoppedPark
                | ProactiveKind::RoutineFailing
                | ProactiveKind::RoutineReconnect
                | ProactiveKind::RoutineSourceStuck
                | ProactiveKind::PriceAlert
                | ProactiveKind::RestockAlert
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProactiveStatus {
    Sent,
    Deferred,
    Dropped,
}

/// One ledgered proactive message. The ledger is the ONLY record
/// of proactive delivery: a message that is not in here was never
/// sent, and a dedupe key in here (any status) never sends again.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProactiveMessage {
    pub id: String,
    pub bot_id: String,
    pub kind: ProactiveKind,
    /// Identifies the SOURCE EVENT (see the projection fns).
    pub dedupe_key: String,
    pub session_id: String,
    /// The text as delivered (already shield-redacted).
    pub text: String,
    pub created_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivered_at: Option<i64>,
    pub status: ProactiveStatus,
    /// Which projection produced it (`shift_report` | `park` |
    /// `routine` | `price_watch` | `notify_owner`).
    pub source: String,
    /// For Deferred entries: the earliest epoch delivery may
    /// happen (the quiet window's end).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deliver_after: Option<i64>,
}

impl ProactiveMessage {
    /// The wire shape served to the owner routes.
    pub fn view(&self) -> serde_json::Value {
        serde_json::json!({
            "id": self.id,
            "bot_id": self.bot_id,
            "kind": self.kind,
            "dedupe_key": self.dedupe_key,
            "session_id": self.session_id,
            "text": self.text,
            "created_at": self.created_at,
            "delivered_at": self.delivered_at,
            "status": self.status,
            "source": self.source,
        })
    }
}

/// Ledger entries kept across the whole roster; the oldest are
/// pruned (the shift-reports bound).
const MAX_MESSAGES_KEPT: usize = 300;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct ProactiveStore {
    #[serde(default)]
    messages: Vec<ProactiveMessage>,
}

pub fn store_path(home: &Path) -> PathBuf {
    home.join("proactive_messages.json")
}

/// Load the ledger at `home`. A missing or corrupt file is an
/// empty ledger (the store is a delivery record — losing it can
/// at worst re-offer one already-sent event, never lose user
/// work).
pub fn load_messages_at(home: &Path) -> Vec<ProactiveMessage> {
    match std::fs::read_to_string(store_path(home)) {
        Ok(body) => serde_json::from_str::<ProactiveStore>(&body)
            .map(|s| s.messages)
            .unwrap_or_default(),
        Err(_) => Vec::new(),
    }
}

/// Persist the ledger (temp file + rename, like the other
/// BOOM_HOME JSON stores), pruned to the newest
/// [`MAX_MESSAGES_KEPT`] entries.
pub fn save_messages_at(home: &Path, messages: &[ProactiveMessage]) -> std::io::Result<()> {
    let kept: &[ProactiveMessage] = if messages.len() > MAX_MESSAGES_KEPT {
        &messages[messages.len() - MAX_MESSAGES_KEPT..]
    } else {
        messages
    };
    let store = ProactiveStore {
        messages: kept.to_vec(),
    };
    let body = serde_json::to_string_pretty(&store)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    let _ = std::fs::create_dir_all(home);
    let tmp = home.join("proactive_messages.json.tmp");
    std::fs::write(&tmp, body)?;
    std::fs::rename(&tmp, store_path(home))
}

/// Dedupe keys of entries actually SENT from the ledger at
/// `home` — the Initiative cross-check's raw material.
pub fn sent_dedupe_keys_at(home: &Path) -> HashSet<String> {
    load_messages_at(home)
        .into_iter()
        .filter(|m| m.status == ProactiveStatus::Sent)
        .map(|m| m.dedupe_key)
        .collect()
}

/// Dedupe keys of entries SENT or DEFERRED at `home`: an event
/// the proactive surface already owns (delivered, or queued for
/// delivery at quiet-end) must not also materialize as an
/// Initiative card.
pub fn sent_or_deferred_dedupe_keys_at(home: &Path) -> HashSet<String> {
    load_messages_at(home)
        .into_iter()
        .filter(|m| matches!(m.status, ProactiveStatus::Sent | ProactiveStatus::Deferred))
        .map(|m| m.dedupe_key)
        .collect()
}

/// One bot's ledger entries at `home`, newest first, capped.
pub fn list_for_bot_at(home: &Path, bot_id: &str, limit: usize) -> Vec<ProactiveMessage> {
    let mut out: Vec<ProactiveMessage> = load_messages_at(home)
        .into_iter()
        .filter(|m| m.bot_id == bot_id)
        .collect();
    out.sort_by_key(|m| std::cmp::Reverse(m.created_at));
    out.truncate(limit);
    out
}

static ID_SEQ: AtomicU64 = AtomicU64::new(0);

fn new_message_id(now: i64) -> String {
    let seq = ID_SEQ.fetch_add(1, Ordering::SeqCst);
    format!("pmsg_{now}_{}_{seq}", std::process::id())
}

// ---------------------------------------------------------------------------
// Time helpers (quiet hours ride the Goal Runner config)
// ---------------------------------------------------------------------------

/// The bot's Goal Runner config at `home` (thin wrapper over the
/// runner store so callers never load the whole store for one
/// bot's quiet window).
pub fn runner_config_at(home: &Path, bot_id: &str) -> RunnerConfig {
    goal_runner::config_for_at(home, bot_id)
}

fn local_minutes(epoch: i64) -> u32 {
    let local = chrono::Local
        .timestamp_opt(epoch, 0)
        .single()
        .unwrap_or_else(|| chrono::Local.timestamp_opt(0, 0).single().unwrap());
    local.hour() * 60 + local.minute()
}

/// Whether `now` falls in the config's quiet window.
pub fn in_quiet_at(config: &RunnerConfig, now: i64) -> bool {
    goal_runner::in_quiet_hours(config, local_minutes(now))
}

/// The epoch at which the CURRENT quiet window ends, or `None`
/// when `now` is not in quiet hours (or no window is configured).
/// Windows may wrap midnight (22:00–07:00): after midnight the
/// end is later today; before midnight it is tomorrow.
pub fn quiet_end_epoch(config: &RunnerConfig, now: i64) -> Option<i64> {
    let start = config.quiet_start.as_deref().and_then(goal_runner::parse_hhmm)?;
    let end = config.quiet_end.as_deref().and_then(goal_runner::parse_hhmm)?;
    if start == end || !goal_runner::in_quiet_hours(config, local_minutes(now)) {
        return None;
    }
    let local = chrono::Local.timestamp_opt(now, 0).single()?;
    let now_mins = local_minutes(now);
    let date = if start < end {
        local.date_naive()
    } else if now_mins >= start {
        // Evening side of a wrapping window: the end is tomorrow.
        local.date_naive().checked_add_days(chrono::Days::new(1))?
    } else {
        // After-midnight side: the end is later today.
        local.date_naive()
    };
    let naive = date.and_hms_opt(end / 60, end % 60, 0)?;
    chrono::Local
        .from_local_datetime(&naive)
        .single()
        .map(|dt| dt.timestamp())
}

/// How many cap-counting entries `bot_id` already holds for the
/// local day containing `now` (Sent + Deferred — a deferred
/// message has already spent its slot).
fn capped_count_for_day(messages: &[ProactiveMessage], bot_id: &str, now: i64) -> u32 {
    let day_start = goal_runner::local_day_start(now);
    messages
        .iter()
        .filter(|m| {
            m.bot_id == bot_id
                && m.kind.counts_toward_cap()
                && matches!(m.status, ProactiveStatus::Sent | ProactiveStatus::Deferred)
                && m.created_at >= day_start
        })
        .count() as u32
}

// ---------------------------------------------------------------------------
// Signal projection — pure reads over the durable stores
// ---------------------------------------------------------------------------

/// One candidate proactive message grown from one durable record,
/// before gating (cap / quiet / dedupe).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProactiveSignal {
    pub kind: ProactiveKind,
    pub dedupe_key: String,
    pub text: String,
    pub source: String,
}

/// Whitespace-folded, char-boundary-truncated excerpt for texts.
fn excerpt(text: &str, max_chars: usize) -> String {
    let folded = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if folded.chars().count() <= max_chars {
        return folded;
    }
    let kept: String = folded.chars().take(max_chars).collect();
    format!("{}…", kept.trim_end())
}

fn format_price(value: f64) -> String {
    if value.fract() == 0.0 {
        format!("{value:.0}")
    } else {
        format!("{value:.2}")
    }
}

/// Project every live proactive signal for one bot at `home`:
/// shift reports (goal completed / run stopped on a park), parks
/// that have waited ≥600s, failing routines (via the Initiative
/// projection, minus events Initiative already owns), unseen
/// price alerts, and unseen restock events. Freshness window:
/// 7 days, like Initiative.
pub fn project_signals_at(home: &Path, bot_id: &str, now: i64) -> Vec<ProactiveSignal> {
    let mut out: Vec<ProactiveSignal> = Vec::new();

    // -- Shift reports: a finished run is news; a run that stopped
    //    with a park standing is a park-class call for the owner.
    for report in shift_reports::list_for_bot_at(home, bot_id, MAX_MESSAGES_KEPT) {
        if now - report.ended_at > initiative::SIGNAL_MAX_AGE_S || report.ended_at > now {
            continue;
        }
        if report.status == "done" {
            let mut text = format!(
                "Goal completed: \"{}\" — {} step(s) closed, {} still open.",
                excerpt(&report.goal_title, 120),
                report.steps_closed.len(),
                report.steps_open.len(),
            );
            if let Some(outcome) = report.outcome.as_deref().filter(|o| !o.trim().is_empty()) {
                text.push_str(&format!(" Outcome: {}", excerpt(outcome, 200)));
            }
            out.push(ProactiveSignal {
                kind: ProactiveKind::GoalCompleted,
                dedupe_key: format!("goal_done:{}", report.run_id),
                text,
                source: "shift_report".to_string(),
            });
        } else if matches!(
            report.status.as_str(),
            "stopped" | "failed" | "interrupted" | "budget_exhausted"
        ) && !report.parks_waiting.is_empty()
        {
            let parks = report
                .parks_waiting
                .iter()
                .map(|p| format!("{} ({})", p.kind, p.tool))
                .collect::<Vec<_>>()
                .join(", ");
            let first = excerpt(&report.parks_waiting[0].text, 200);
            out.push(ProactiveSignal {
                kind: ProactiveKind::RunStoppedPark,
                dedupe_key: format!("run_park:{}", report.run_id),
                text: format!(
                    "Run stopped: \"{}\" is waiting on you — {parks}. {first}",
                    excerpt(&report.goal_title, 120),
                ),
                source: "shift_report".to_string(),
            });
        }
    }

    // -- Parks: a question that has stood unanswered for ten
    //    minutes is no longer "in the panel", it is a blockage.
    for record in park_questions::list_at(home) {
        if record.bot_id != bot_id {
            continue;
        }
        if now - record.created_at < 600 || record.expires_at <= now {
            continue;
        }
        out.push(ProactiveSignal {
            kind: ProactiveKind::ParkWaiting,
            dedupe_key: format!("park:{}", record.id),
            text: format!(
                "Waiting for you ({}): {}",
                record.kind,
                excerpt(&record.text, 300)
            ),
            source: "park".to_string(),
        });
    }

    // -- Routines: reuse the Initiative projection verbatim (same
    //    dedupe keys, so the two surfaces can never double-report
    //    one event), keeping only the two routine kinds — and
    //    skipping any event an Initiative suggestion already owns
    //    in ANY status (the card owns the event; a proactive copy
    //    would be the same news twice).
    let initiative_keys: HashSet<String> = initiative::load_data(home)
        .suggestions
        .into_iter()
        .map(|s| s.dedupe_key)
        .collect();
    let session_id = format!("botmsg_{bot_id}");
    let jobs = crate::tools::cron::list_jobs_at(home, Some(bot_id));
    for signal in initiative::signals_from_cron_jobs(&jobs, bot_id, &session_id, now) {
        let kind = match signal.kind {
            SuggestionKind::RoutineFailing => ProactiveKind::RoutineFailing,
            SuggestionKind::RoutineReconnect => ProactiveKind::RoutineReconnect,
            _ => continue,
        };
        if initiative_keys.contains(&signal.dedupe_key) {
            continue;
        }
        out.push(ProactiveSignal {
            kind,
            dedupe_key: signal.dedupe_key,
            text: format!("{} — {}", signal.title, excerpt(&signal.detail, 300)),
            source: "routine".to_string(),
        });
    }

    // -- Routines auto-paused on a stuck source (Q19): the job's
    //    own `source_stuck` record is the event. One signal per
    //    pause (dedupe key carries `paused_at`); the record is
    //    cleared by the owner's unpause, which also re-validates
    //    any deferred copy of this signal away. Freshness uses
    //    the same 7-day window as every other projection.
    for job in &jobs {
        let Some(stuck) = &job.source_stuck else {
            continue;
        };
        if now - stuck.paused_at > initiative::SIGNAL_MAX_AGE_S || stuck.paused_at > now {
            continue;
        }
        let name = job
            .name
            .clone()
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| excerpt(&job.prompt, 60));
        let since_local = chrono::Local
            .timestamp_opt(stuck.since, 0)
            .single()
            .map(|dt| dt.format("%Y-%m-%d %H:%M").to_string())
            .unwrap_or_else(|| stuck.since.to_string());
        out.push(ProactiveSignal {
            kind: ProactiveKind::RoutineSourceStuck,
            dedupe_key: format!("routine_stuck:{}:{}", job.id, stuck.paused_at),
            text: format!(
                "Routine paused — source stuck: \"{name}\" — its source ({}) has been \
                 unreadable since {since_local} ({} failed checks in a row). \
                 Last error: {} I paused the routine so it stops polling a dead \
                 source; re-enable it from the Routines panel once the source is back.",
                excerpt(&stuck.label, 160),
                stuck.checks,
                excerpt(&stuck.last_error, 200),
            ),
            source: "routine".to_string(),
        });
    }

    // -- Price alerts: an unseen drop the owner asked to watch.
    let store = pw::load_store_at(home);
    for alert in &store.alerts {
        if alert.bot_id != bot_id || alert.seen {
            continue;
        }
        if now - alert.created_at > initiative::SIGNAL_MAX_AGE_S || alert.created_at > now {
            continue;
        }
        let label = if alert.note.trim().is_empty() {
            alert.url.clone()
        } else {
            alert.note.clone()
        };
        let currency = alert.currency.as_deref().unwrap_or("");
        let text = match alert.old_price {
            Some(old) => {
                let base = format!(
                    "Price drop: {} — {} → {} {}",
                    excerpt(&label, 120),
                    format_price(old),
                    format_price(alert.new_price),
                    currency
                );
                // Same rounded percent the Deal Watcher screen
                // shows (shared arithmetic in `pw::drop_pct`);
                // absent when no real drop percent exists.
                match pw::drop_pct(old, alert.new_price) {
                    Some(pct) => format!("{} (−{pct}%)", base.trim_end()),
                    None => base,
                }
            }
            None => format!(
                "Price alert: {} — now {} {}",
                excerpt(&label, 120),
                format_price(alert.new_price),
                currency
            ),
        };
        out.push(ProactiveSignal {
            kind: ProactiveKind::PriceAlert,
            dedupe_key: format!("price:{}", alert.id),
            text: text.trim_end().to_string(),
            source: "price_watch".to_string(),
        });
    }

    // -- Restocks: an unseen out-of-stock → in-stock transition
    //    on a watch the owner asked for (same store, same 7-day
    //    freshness window as the price alerts above).
    for event in &store.restocks {
        if event.bot_id != bot_id || event.seen {
            continue;
        }
        if now - event.created_at > initiative::SIGNAL_MAX_AGE_S || event.created_at > now {
            continue;
        }
        let label = if event.note.trim().is_empty() {
            event.url.clone()
        } else {
            event.note.clone()
        };
        let text = match event.price {
            Some(price) => format!(
                "Back in stock: {} — now {} {}",
                excerpt(&label, 120),
                format_price(price),
                event.currency.as_deref().unwrap_or("")
            )
            .trim_end()
            .to_string(),
            None => format!("Back in stock: {}", excerpt(&label, 120)),
        };
        out.push(ProactiveSignal {
            kind: ProactiveKind::RestockAlert,
            dedupe_key: format!("restock:{}", event.id),
            text,
            source: "price_watch".to_string(),
        });
    }

    out
}

// ---------------------------------------------------------------------------
// The tick — deferred delivery, then new signals
// ---------------------------------------------------------------------------

/// What one [`tick_at`] did, for tests and the poll's log line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TickOutcome {
    pub sent: usize,
    pub deferred: usize,
    pub dropped: usize,
}

/// Append one (already redacted) text to the bot's DM and mark
/// its ledger entry Sent.
fn deliver(
    storage: &dyn Storage,
    entry: &mut ProactiveMessage,
    now: i64,
    outcome: &mut TickOutcome,
) {
    storage.append_session_message(&entry.session_id, "assistant", &entry.text);
    entry.status = ProactiveStatus::Sent;
    entry.delivered_at = Some(now);
    entry.deliver_after = None;
    outcome.sent += 1;
}

/// One proactive tick against explicit home + storage (the
/// testable core of [`poll_proactive`]).
pub fn tick_at(home: &Path, storage: &dyn Storage, now: i64) -> TickOutcome {
    tick_with_shield_at(home, storage, now, &shield())
}

fn tick_with_shield_at(
    home: &Path,
    storage: &dyn Storage,
    now: i64,
    shield: &SecretShield,
) -> TickOutcome {
    let mut outcome = TickOutcome::default();
    let (config, _bad) = config_from_raw(storage.proactive_config_raw().as_deref());
    let bots = storage.list_bots();
    let live_ids: HashSet<&str> = bots.iter().map(|b| b.id.as_str()).collect();
    let mut messages = load_messages_at(home);
    let mut dirty = false;

    // Ledger hygiene: deferred entries of a deleted bot can never
    // be delivered — drop them so the ledger tells the truth.
    for entry in messages.iter_mut() {
        if entry.status == ProactiveStatus::Deferred && !live_ids.contains(entry.bot_id.as_str()) {
            entry.status = ProactiveStatus::Dropped;
            entry.deliver_after = None;
            outcome.dropped += 1;
            dirty = true;
        }
    }

    for bot in &bots {
        if !effective_enabled(&config, bot) {
            // The owner's OFF is absolute for NEW work and for
            // pending deliveries alike: this bot's deferred
            // entries simply wait (they are not dropped — turning
            // the switch back on resumes them).
            continue;
        }
        let session_id = format!("botmsg_{}", bot.id);
        let runner_config = runner_config_at(home, &bot.id);
        let in_quiet = in_quiet_at(&runner_config, now);
        let projection = project_signals_at(home, &bot.id, now);
        let projection_keys: HashSet<&str> =
            projection.iter().map(|s| s.dedupe_key.as_str()).collect();

        // 1. Deferred entries that are due.
        for entry in messages.iter_mut().filter(|m| {
            m.bot_id == bot.id
                && m.status == ProactiveStatus::Deferred
                && m.deliver_after.map(|t| t <= now).unwrap_or(true)
        }) {
            if in_quiet {
                // Still quiet: push delivery to the (new) end of
                // the window instead of waking the owner.
                if let Some(end) = quiet_end_epoch(&runner_config, now) {
                    if entry.deliver_after != Some(end) {
                        entry.deliver_after = Some(end);
                        dirty = true;
                    }
                }
                continue;
            }
            if entry.kind.needs_revalidation()
                && !projection_keys.contains(entry.dedupe_key.as_str())
            {
                // The world moved on while this waited — the
                // signal is gone, so the message would be stale.
                entry.status = ProactiveStatus::Dropped;
                entry.deliver_after = None;
                outcome.dropped += 1;
                dirty = true;
                continue;
            }
            deliver(storage, entry, now, &mut outcome);
            dirty = true;
        }

        // 2. New signals, park-class first (they are the ones the
        //    owner is blocking).
        let mut ordered: Vec<&ProactiveSignal> = projection.iter().collect();
        ordered.sort_by_key(|s| if s.kind.is_park_class() { 0 } else { 1 });
        let mut known: HashSet<String> = messages
            .iter()
            .filter(|m| m.bot_id == bot.id)
            .map(|m| m.dedupe_key.clone())
            .collect();
        let mut capped_used = capped_count_for_day(&messages, &bot.id, now);
        for signal in ordered {
            if known.contains(&signal.dedupe_key) {
                continue;
            }
            let (redacted, _) = shield.redact(&signal.text);
            if signal.kind == ProactiveKind::ParkWaiting {
                // Park exception: it has already waited ≥600s —
                // quiet hours and the cap do not apply.
                let mut entry = ProactiveMessage {
                    id: new_message_id(now),
                    bot_id: bot.id.clone(),
                    kind: signal.kind,
                    dedupe_key: signal.dedupe_key.clone(),
                    session_id: session_id.clone(),
                    text: redacted,
                    created_at: now,
                    delivered_at: None,
                    status: ProactiveStatus::Deferred,
                    source: signal.source.clone(),
                    deliver_after: None,
                };
                deliver(storage, &mut entry, now, &mut outcome);
                known.insert(entry.dedupe_key.clone());
                messages.push(entry);
                dirty = true;
                continue;
            }
            if in_quiet {
                let entry = ProactiveMessage {
                    id: new_message_id(now),
                    bot_id: bot.id.clone(),
                    kind: signal.kind,
                    dedupe_key: signal.dedupe_key.clone(),
                    session_id: session_id.clone(),
                    text: redacted,
                    created_at: now,
                    delivered_at: None,
                    status: ProactiveStatus::Deferred,
                    source: signal.source.clone(),
                    deliver_after: quiet_end_epoch(&runner_config, now),
                };
                if signal.kind.counts_toward_cap() {
                    capped_used += 1;
                }
                known.insert(entry.dedupe_key.clone());
                messages.push(entry);
                outcome.deferred += 1;
                dirty = true;
                continue;
            }
            if signal.kind.counts_toward_cap() && capped_used >= config.daily_cap {
                // Over the cap: NO ledger entry — a later tick
                // (tomorrow, or after the owner raises the cap)
                // reconsiders the still-live signal.
                continue;
            }
            let mut entry = ProactiveMessage {
                id: new_message_id(now),
                bot_id: bot.id.clone(),
                kind: signal.kind,
                dedupe_key: signal.dedupe_key.clone(),
                session_id: session_id.clone(),
                text: redacted,
                created_at: now,
                delivered_at: None,
                status: ProactiveStatus::Deferred,
                source: signal.source.clone(),
                deliver_after: None,
            };
            deliver(storage, &mut entry, now, &mut outcome);
            if signal.kind.counts_toward_cap() {
                capped_used += 1;
            }
            known.insert(entry.dedupe_key.clone());
            messages.push(entry);
            dirty = true;
        }
    }

    if dirty {
        if let Err(e) = save_messages_at(home, &messages) {
            eprintln!("[boom-core] proactive ledger save failed: {e}");
        }
    }
    outcome
}

// ---------------------------------------------------------------------------
// Bot-authored notes (`notify_owner` tool)
// ---------------------------------------------------------------------------

/// How a bot note ended up: delivered now, or deferred to the
/// end of the quiet window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoteOutcome {
    Sent,
    Deferred,
}

impl NoteOutcome {
    pub fn status_str(&self) -> &'static str {
        match self {
            NoteOutcome::Sent => "sent",
            NoteOutcome::Deferred => "deferred",
        }
    }
}

/// Send one bot-authored note to the owner's DM on the bot's
/// behalf (the `notify_owner` tool's core). Refusals are honest
/// `Err` strings the tool relays to the model; a refused note is
/// NEVER ledgered and its text is never stored anywhere.
pub fn send_bot_note_at(
    home: &Path,
    storage: &dyn Storage,
    bot: &Bot,
    session_id: &str,
    text: &str,
    now: i64,
) -> Result<NoteOutcome, String> {
    send_bot_note_with_shield_at(home, storage, bot, session_id, text, now, &shield())
}

fn send_bot_note_with_shield_at(
    home: &Path,
    storage: &dyn Storage,
    bot: &Bot,
    session_id: &str,
    text: &str,
    now: i64,
    shield: &SecretShield,
) -> Result<NoteOutcome, String> {
    let dm_session = format!("botmsg_{}", bot.id);
    if session_id == dm_session {
        return Err(
            "you are already in your direct conversation with the owner — just reply \
             normally in this conversation instead of using notify_owner"
                .to_string(),
        );
    }
    let (config, _bad) = config_from_raw(storage.proactive_config_raw().as_deref());
    if !effective_enabled(&config, bot) {
        return Err(
            "the owner has turned proactive messages off for you — this note was not sent"
                .to_string(),
        );
    }
    let text: String = text.trim().chars().take(1000).collect();
    if text.is_empty() {
        return Err("the note text is empty — nothing was sent".to_string());
    }
    if !shield.scan(&text).is_empty() {
        return Err(
            "the note contains sensitive data (a tracked secret) — it was not sent and \
             nothing was stored. Rephrase without the secret value"
                .to_string(),
        );
    }
    let mut messages = load_messages_at(home);
    if capped_count_for_day(&messages, &bot.id, now) >= config.daily_cap {
        return Err(format!(
            "the daily proactive-message cap for this bot is {} and it is already \
             reached — this note was not sent",
            config.daily_cap
        ));
    }
    let runner_config = runner_config_at(home, &bot.id);
    let mut entry = ProactiveMessage {
        id: new_message_id(now),
        bot_id: bot.id.clone(),
        kind: ProactiveKind::BotNote,
        dedupe_key: format!("bot_note:{}:{}:{}", bot.id, now, new_message_id(now)),
        session_id: dm_session.clone(),
        text: text.clone(),
        created_at: now,
        delivered_at: None,
        status: ProactiveStatus::Deferred,
        source: "notify_owner".to_string(),
        deliver_after: None,
    };
    let outcome = if in_quiet_at(&runner_config, now) {
        entry.deliver_after = quiet_end_epoch(&runner_config, now);
        messages.push(entry);
        NoteOutcome::Deferred
    } else {
        let mut outcome = TickOutcome::default();
        deliver(storage, &mut entry, now, &mut outcome);
        messages.push(entry);
        NoteOutcome::Sent
    };
    save_messages_at(home, &messages)
        .map_err(|e| format!("proactive ledger save failed: {e}"))?;
    Ok(outcome)
}

// ---------------------------------------------------------------------------
// The background poll (cron tick hook)
// ---------------------------------------------------------------------------

/// Refuses to overlap a still-running previous poll — the
/// price-watcher discipline.
static POLL_RUNNING: AtomicBool = AtomicBool::new(false);

/// One Proactive Messages poll, run on the cron scheduler's tick
/// (see `server::cron`). Synchronous ledger work only — delivery
/// is a session append, never a turn.
pub async fn poll_proactive(state: &AppState) {
    if POLL_RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }
    let home = boom_home_dir();
    let outcome = tick_at(&home, state.storage.as_ref(), now_epoch());
    if outcome.sent > 0 || outcome.deferred > 0 || outcome.dropped > 0 {
        state.api_log(format!(
            "proactive: sent {} deferred {} dropped {}",
            outcome.sent, outcome.deferred, outcome.dropped
        ));
    }
    POLL_RUNNING.store(false, Ordering::SeqCst);
}

#[cfg(test)]
#[path = "proactive_tests.rs"]
mod proactive_tests;
