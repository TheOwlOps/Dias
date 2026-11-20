//! Goal Runner (P1): the per-bot continuation engine.
//!
//! Boom already gives every bot a durable GOAL (`tools/goals.rs`,
//! `goals.json`) and a per-session plan — but before P1 nothing
//! ever OPENED a turn to pursue the goal on its own: a turn ended,
//! the work stopped. The Goal Runner closes that gap. On the
//! routines scheduler's tick it looks at each bot and, when ALL of
//! these hold, opens ONE continuation turn on the bot's canonical
//! DM session through the ordinary turn path (so factory context,
//! broker, goal/plan injection and the per-bot turn lock all
//! apply exactly as for a user message):
//!
//! - the owner enabled the runner for THIS bot (default OFF);
//! - the bot has an active goal with at least one open step;
//! - no turn is already running for the bot;
//! - no PAYMENT approval is parked for the bot — a parked payment
//!   PAUSES the engine until the owner decides; the runner never
//!   proceeds past a payment on its own;
//! - the bot is not blocked on a human check — a challenge-help
//!   wait in flight, or the challenge help flag still standing in
//!   its browser after an unreleased wait, PAUSES the engine the
//!   same way (the owner clears the check in the live view; the
//!   engine never burns ticks against the wall);
//! - the bot is inside its configured quiet hours — no, it must
//!   be OUTSIDE them;
//! - today's budgets (continuation turns + ledger tokens) are
//!   not exhausted;
//! - the bot's own provider quota is not exhausted (only checked
//!   for a per-bot provider override — the shared global
//!   provider's quota is a daily-token-budget concern, not a
//!   per-bot hard stop).
//!
//! Honest scope: Boom is local-first — the runner only runs
//! while Boom runs. Nothing here pretends to be an always-on
//! cloud worker.
//!
//! State lives in `goal_runner.json` next to the other stores:
//! per-bot config, the run journal (for the Tasks feed + boot
//! reconciliation), and the current pause episode per bot (P5's
//! Initiative signals read those). The GOAL itself is never
//! duplicated — `goals.json` stays the single source of truth.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::tools::goals::{active_goal_at, goals_at, BotGoal};

use super::routes::bots::{run_bot_message_turn_full, BotTurnError};
use super::state::{boom_home_dir, bot_turn_key, now_epoch, AppState, Bot};

/// Default daily continuation-turn budget per bot.
const DEFAULT_DAILY_TURN_BUDGET: u32 = 24;
/// Default daily token budget per bot (usage-ledger tokens).
const DEFAULT_DAILY_TOKEN_BUDGET: u64 = 500_000;
/// The run journal is pruned to the most recent runs.
const MAX_RUNS_KEPT: usize = 200;
/// Excerpt of a continuation turn's outcome kept on the run.
const OUTCOME_CHARS: usize = 300;

// ---------------------------------------------------------------------------
// Config + store
// ---------------------------------------------------------------------------

/// Per-bot Goal Runner configuration. `enabled` defaults to
/// FALSE — the engine never starts for a bot its owner has not
/// switched on.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RunnerConfig {
    pub enabled: bool,
    pub daily_turn_budget: u32,
    pub daily_token_budget: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_start: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_end: Option<String>,
}

impl Default for RunnerConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            daily_turn_budget: DEFAULT_DAILY_TURN_BUDGET,
            daily_token_budget: DEFAULT_DAILY_TOKEN_BUDGET,
            quiet_start: None,
            quiet_end: None,
        }
    }
}

/// One journaled continuation run (Tasks feed + boot reconcile).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RunnerRun {
    pub id: String,
    pub bot_id: String,
    pub goal_id: String,
    pub goal_title: String,
    pub session_id: String,
    /// running | done | failed | stopped | skipped | interrupted
    pub status: String,
    pub started_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    /// Steps of the run's goal already done when the run opened
    /// (scoped repeat guard): the finish path compares it with
    /// the count at finish time to tell a run that made progress
    /// from one that did not. `None` on runs journaled before
    /// the guard existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steps_done_start: Option<usize>,
    /// Indexes (0-based) of the goal's steps that were already
    /// done when this run started — the baseline the shift
    /// report (`server::shift_reports`) diffs the goal's state
    /// at close against, so step closures are attributed to the
    /// run that actually closed them. `None` on runs journaled
    /// before shift reports existed (their reports leave the
    /// closed list empty rather than guessing).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steps_done_at_start: Option<Vec<u32>>,
}

/// A bot's current pause episode: the engine wants to work but a
/// hard stop holds it. `since` is when the episode STARTED — a
/// continuing episode keeps its original stamp (P5's dedupe pins
/// it; re-stamping every tick would mint a new event each 30s).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RunnerPause {
    /// "payment" | "budget" | "challenge" | "denied" | "no_progress"
    pub reason: String,
    pub since: i64,
    pub goal_title: String,
}

/// The identifying shape of one payment call (scoped repeat
/// guard): what the approval broker saw when the owner denied
/// it. Matching is deliberately conservative — see
/// [`fingerprints_match`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PaymentFingerprint {
    pub tool: String,
    pub amount: Option<String>,
    pub currency: Option<String>,
    pub description: Option<String>,
}

/// One payment the owner DENIED during an autonomous turn
/// (Goal Runner continuation or long run). The record is scoped
/// to the goal that was active at deny time: while it stands,
/// the Goal Runner does not open new turns for that goal, and
/// the broker refuses the same payment again instead of
/// re-parking it for the owner to deny a second time. Only the
/// owner clears a record (Goal panel route); resuming the goal
/// does NOT clear it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DeniedPayment {
    pub id: String,
    pub bot_id: String,
    pub goal_id: Option<String>,
    pub goal_title: Option<String>,
    /// 1-based index of the goal's first open step at deny time
    /// (a hint for the owner, not an identity).
    pub step_hint: Option<usize>,
    pub fingerprint: PaymentFingerprint,
    pub denied_at: i64,
    pub approval_id: String,
}

/// Per-bot accounting of challenge (human-check) park episodes
/// for the CURRENT goal (scoped repeat guard). An episode is
/// counted once, on the transition into the parked state — a
/// park that stands across many ticks is still one episode.
/// Two episodes with no real resolution between them cap the
/// goal: the runner stops opening turns until the owner clears
/// the block or the goal changes.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ChallengeTrack {
    #[serde(default)]
    pub goal_id: Option<String>,
    #[serde(default)]
    pub parks: u32,
    #[serde(default)]
    pub in_park: bool,
    #[serde(default)]
    pub capped: bool,
    /// `at_ms` of the newest sidecar help resolution this track
    /// has already consumed. The sidecar keeps only the LAST
    /// resolution per bot, indefinitely — without this marker a
    /// stale "done" from an earlier episode would reset every
    /// later episode too.
    #[serde(default)]
    pub last_resolution_at_ms: u64,
}

/// Per-bot accounting of consecutive Goal Runner runs that
/// finished without completing a step, for the CURRENT goal
/// (scoped repeat guard). Two in a row cap the goal: the
/// runner stops opening turns until the owner clears the
/// block, the goal makes progress, or the goal changes.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ProgressTrack {
    #[serde(default)]
    pub goal_id: Option<String>,
    #[serde(default)]
    pub streak: u32,
    #[serde(default)]
    pub capped: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GoalRunnerStore {
    #[serde(default)]
    pub configs: HashMap<String, RunnerConfig>,
    #[serde(default)]
    pub runs: Vec<RunnerRun>,
    #[serde(default)]
    pub pauses: HashMap<String, RunnerPause>,
    /// Scoped repeat guard: payments the owner denied during
    /// autonomous turns (see [`DeniedPayment`]).
    #[serde(default)]
    pub denied_payments: Vec<DeniedPayment>,
    /// Scoped repeat guard: challenge-park accounting per bot.
    #[serde(default)]
    pub challenge_tracks: HashMap<String, ChallengeTrack>,
    /// Scoped repeat guard: no-progress accounting per bot.
    #[serde(default)]
    pub progress_tracks: HashMap<String, ProgressTrack>,
}

impl GoalRunnerStore {
    /// The bot's config, or the default (engine OFF) when unset.
    pub fn config_for(&self, bot_id: &str) -> RunnerConfig {
        self.configs.get(bot_id).cloned().unwrap_or_default()
    }

    /// Continuation turns this bot has started since `day_start`.
    pub fn turns_today(&self, bot_id: &str, day_start: i64) -> u32 {
        self.runs
            .iter()
            .filter(|r| r.bot_id == bot_id && r.started_at >= day_start)
            .count() as u32
    }

    /// The bot's most recent run, if any.
    pub fn last_run(&self, bot_id: &str) -> Option<&RunnerRun> {
        self.runs
            .iter()
            .filter(|r| r.bot_id == bot_id)
            .max_by_key(|r| r.started_at)
    }

    fn prune(&mut self) {
        if self.runs.len() > MAX_RUNS_KEPT {
            let excess = self.runs.len() - MAX_RUNS_KEPT;
            self.runs.drain(..excess);
        }
    }
}

fn store_path_at(home: &Path) -> PathBuf {
    home.join("goal_runner.json")
}

pub fn load_store_at(home: &Path) -> GoalRunnerStore {
    std::fs::read_to_string(store_path_at(home))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save_store_at(home: &Path, store: &GoalRunnerStore) -> Result<(), String> {
    let body = serde_json::to_string_pretty(store)
        .map_err(|e| format!("goal runner store encode: {e}"))?;
    std::fs::write(store_path_at(home), body)
        .map_err(|e| format!("goal runner store write: {e}"))
}

pub fn load_store() -> GoalRunnerStore {
    load_store_at(&boom_home_dir())
}

/// One bot's config at `home` (defaults when unset) — the thin
/// getter other modules (Proactive Messages' quiet hours) use
/// instead of loading the whole store themselves.
pub fn config_for_at(home: &Path, bot_id: &str) -> RunnerConfig {
    load_store_at(home).config_for(bot_id)
}

/// Serializes every load→mutate→save cycle on the goal-runner
/// store (store-race audit V6). `goal_runner.json` has three
/// concurrent writers — the cron tick's run-start records,
/// `finish_run` from each continuation task, and the owner's
/// config updates from the Goal panel — and unlocked writers each
/// loaded the same snapshot, so the last save silently dropped a
/// run journal entry or an owner toggle. Every mutation now runs
/// through [`mutate_store_at`]: lock → load → mutate → save (only
/// when the mutation reports itself dirty, preserving the
/// save-on-change behavior the writers had). The closure must
/// touch ONLY this store — no other store's mutator is called
/// while the guard is held, so no cross-store lock cycle exists.
static STORE_WRITE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn store_write_lock() -> std::sync::MutexGuard<'static, ()> {
    STORE_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// One serialized read-modify-write on the store at `home`. The
/// closure returns `(dirty, out)`; the store is persisted only
/// when `dirty` is true.
fn mutate_store_at<T>(
    home: &Path,
    f: impl FnOnce(&mut GoalRunnerStore) -> (bool, T),
) -> T {
    let _guard = store_write_lock();
    let mut store = load_store_at(home);
    let (dirty, out) = f(&mut store);
    if dirty {
        if let Err(e) = save_store_at(home, &store) {
            eprintln!("[boom-core] goal runner store save failed: {e}");
        }
    }
    out
}

/// Boot reconciliation: runs the previous process left `running`
/// become `interrupted` (the continuation turn died with the
/// process; the GOAL is untouched and the next tick may start a
/// fresh continuation). Returns true when anything changed.
pub fn reconcile_at(home: &Path) -> bool {
    let now = now_epoch();
    let interrupted = mutate_store_at(home, |store| {
        let mut settled = Vec::new();
        for run in store.runs.iter_mut() {
            if run.status == "running" {
                run.status = "interrupted".to_string();
                run.ended_at = Some(now);
                run.outcome = Some(
                    "Boom restarted while this continuation turn was running.".to_string(),
                );
                settled.push(run.clone());
            }
        }
        let changed = !settled.is_empty();
        (changed, settled)
    });
    // A reconciled run closed too — it gets its shift report
    // like any other settled run (generated outside the lock).
    for run in &interrupted {
        super::shift_reports::record_goal_run_at(home, run);
    }
    !interrupted.is_empty()
}

pub fn reconcile_goal_runner() {
    reconcile_at(&boom_home_dir());
}

/// All journaled runs, newest first (Tasks feed).
pub fn list_runs() -> Vec<RunnerRun> {
    let mut runs = load_store().runs;
    runs.sort_by_key(|r| std::cmp::Reverse(r.started_at));
    runs
}

/// The current pause episodes as plain facts for P5's Initiative
/// signals: (bot_id, pause) pairs.
pub fn pause_facts() -> Vec<(String, RunnerPause)> {
    load_store()
        .pauses
        .into_iter()
        .collect()
}

// ---------------------------------------------------------------------------
// Scoped repeat guard: denied payments, challenge cap, no-progress cap
// ---------------------------------------------------------------------------

fn normalize_fingerprint_text(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Conservative identity check for a payment call: true only
/// when the incoming call is the SAME payment as the stored
/// (denied) one on every field. The tool must match exactly;
/// the amount must be present on the incoming call and equal;
/// currency and description compare case-insensitively (the
/// description after whitespace normalization), with
/// `None == None` counting as equal. Any doubt is a non-match:
/// a payment that is not provably the denied one goes through
/// the ordinary approval path, never the repeat guard.
pub fn fingerprints_match(stored: &PaymentFingerprint, incoming: &PaymentFingerprint) -> bool {
    if stored.tool != incoming.tool {
        return false;
    }
    match (&stored.amount, &incoming.amount) {
        (Some(a), Some(b)) if a == b => {}
        _ => return false,
    }
    let currency_eq = match (&stored.currency, &incoming.currency) {
        (None, None) => true,
        (Some(a), Some(b)) => a.to_lowercase() == b.to_lowercase(),
        _ => false,
    };
    if !currency_eq {
        return false;
    }
    match (&stored.description, &incoming.description) {
        (None, None) => true,
        (Some(a), Some(b)) => normalize_fingerprint_text(a) == normalize_fingerprint_text(b),
        _ => false,
    }
}

/// Store-level insert of one denied-payment record, serialized
/// through [`mutate_store_at`]. Dedupes on (bot, goal,
/// fingerprint): a repeat deny of the same payment refreshes
/// `denied_at` / `approval_id` on the existing record instead
/// of piling up a second one.
pub(crate) fn insert_denied_payment_at(home: &Path, record: DeniedPayment) {
    mutate_store_at(home, |store| {
        if let Some(existing) = store.denied_payments.iter_mut().find(|r| {
            r.bot_id == record.bot_id
                && r.goal_id == record.goal_id
                && fingerprints_match(&r.fingerprint, &record.fingerprint)
        }) {
            existing.denied_at = record.denied_at;
            existing.approval_id = record.approval_id.clone();
            return (true, ());
        }
        store.denied_payments.push(record);
        (true, ())
    });
}

/// Record a payment the owner just denied — but ONLY when the
/// deny belongs to an autonomous context: a Goal Runner run or
/// a long run currently `running` for this bot. A deny on an
/// ordinary owner-driven turn records nothing (the owner is
/// right there; there is no autonomous loop to guard). Returns
/// true when a record was written or refreshed.
pub fn record_denied_payment(
    bot_id: &str,
    fp: PaymentFingerprint,
    approval_id: &str,
) -> bool {
    record_denied_payment_at(&boom_home_dir(), bot_id, fp, approval_id)
}

/// [`record_denied_payment`] against the stores at `home`.
pub(crate) fn record_denied_payment_at(
    home: &Path,
    bot_id: &str,
    fp: PaymentFingerprint,
    approval_id: &str,
) -> bool {
    let store = load_store_at(home);
    let in_goal_run = store
        .runs
        .iter()
        .any(|r| r.bot_id == bot_id && r.status == "running");
    let in_long_run = super::long_runs::load_store_at(home)
        .running_for_bot(bot_id)
        .is_some();
    if !in_goal_run && !in_long_run {
        return false;
    }
    let goal = active_goal_at(&home.join("goals.json"), bot_id);
    let (goal_id, goal_title, step_hint) = match &goal {
        Some(g) => (
            Some(g.id.clone()),
            Some(g.title.clone()),
            g.steps.iter().position(|s| !s.done).map(|i| i + 1),
        ),
        None => (None, None, None),
    };
    let seq = RUN_SEQ.fetch_add(1, Ordering::SeqCst);
    let now = now_epoch();
    insert_denied_payment_at(
        home,
        DeniedPayment {
            id: format!("deny_{now}_{}_{seq}", std::process::id()),
            bot_id: bot_id.to_string(),
            goal_id,
            goal_title,
            step_hint,
            fingerprint: fp,
            denied_at: now,
            approval_id: approval_id.to_string(),
        },
    );
    true
}

/// The standing denied-payment record for this bot that the
/// incoming payment provably repeats, if any.
pub fn denied_payment_for(
    bot_id: &str,
    fp: &PaymentFingerprint,
) -> Option<DeniedPayment> {
    denied_payment_for_at(&boom_home_dir(), bot_id, fp)
}

/// [`denied_payment_for`] against the store at `home`.
pub(crate) fn denied_payment_for_at(
    home: &Path,
    bot_id: &str,
    fp: &PaymentFingerprint,
) -> Option<DeniedPayment> {
    load_store_at(home)
        .denied_payments
        .iter()
        .find(|r| r.bot_id == bot_id && fingerprints_match(&r.fingerprint, fp))
        .cloned()
}

/// Owner action: clear ONE denied-payment record. Returns true
/// when a record was actually removed.
pub fn clear_denied_payment(bot_id: &str, record_id: &str) -> bool {
    clear_denied_payment_at(&boom_home_dir(), bot_id, record_id)
}

/// [`clear_denied_payment`] against the store at `home`.
pub fn clear_denied_payment_at(home: &Path, bot_id: &str, record_id: &str) -> bool {
    mutate_store_at(home, |store| {
        let before = store.denied_payments.len();
        store
            .denied_payments
            .retain(|r| !(r.bot_id == bot_id && r.id == record_id));
        let removed = store.denied_payments.len() != before;
        (removed, removed)
    })
}

/// Owner action: clear the bot's SOFT repeat-guard blocks —
/// the challenge cap and the no-progress cap. Denied-payment
/// records are NOT soft blocks: they stand until the owner
/// clears the specific record. This is the one canonical name
/// for the operation; the goal-resume path in `tools/goals.rs`
/// calls it too (resuming a goal is the owner saying "try
/// again", which is exactly what the soft blocks wait for).
pub fn clear_soft_blocks(bot_id: &str) {
    clear_soft_blocks_at(&boom_home_dir(), bot_id);
}

/// [`clear_soft_blocks`] against the store at `home`.
pub fn clear_soft_blocks_at(home: &Path, bot_id: &str) {
    mutate_store_at(home, |store| {
        let challenge = store.challenge_tracks.remove(bot_id).is_some();
        let progress = store.progress_tracks.remove(bot_id).is_some();
        (challenge || progress, ())
    });
}

/// The bot's standing repeat-guard blocks, in the shape the
/// Goal Runner route returns: the denied-payment records, the
/// challenge-cap state, and the no-progress state.
pub fn runner_blocks_view(bot_id: &str) -> serde_json::Value {
    runner_blocks_view_at(&boom_home_dir(), bot_id)
}

/// [`runner_blocks_view`] against the store at `home`.
pub fn runner_blocks_view_at(home: &Path, bot_id: &str) -> serde_json::Value {
    let store = load_store_at(home);
    let denied: Vec<&DeniedPayment> = store
        .denied_payments
        .iter()
        .filter(|r| r.bot_id == bot_id)
        .collect();
    let challenge = store.challenge_tracks.get(bot_id).map(|t| {
        serde_json::json!({
            "goal_id": t.goal_id,
            "parks": t.parks,
            "capped": t.capped,
        })
    });
    let no_progress = store.progress_tracks.get(bot_id).map(|t| {
        serde_json::json!({
            "goal_id": t.goal_id,
            "streak": t.streak,
            "capped": t.capped,
        })
    });
    serde_json::json!({
        "denied_payments": denied,
        "challenge": challenge,
        "no_progress": no_progress,
    })
}

/// Advance one bot's challenge-park accounting by one poll
/// observation. Pure over the track so the state machine is
/// unit-testable without a sidecar. Rules:
///
/// - a different goal starts a fresh track;
/// - a FRESH resolution (its `at_ms` newer than the consumed
///   marker) with outcome "done" resets the track — the owner
///   really cleared the check; a fresh "skipped" resolution is
///   consumed (marker advances) but does NOT reset;
/// - entering the parked state counts ONE episode, however
///   many ticks the park stands for; leaving it only clears
///   `in_park`;
/// - the second episode caps the track.
///
/// Returns the new track plus whether THIS observation is the
/// transition into `capped` (the poll journals the cap run
/// exactly once, on that transition).
pub fn update_challenge_track(
    track: &ChallengeTrack,
    goal_id: Option<&str>,
    parked_now: bool,
    resolution_done: bool,
    resolution_at_ms: u64,
) -> (ChallengeTrack, bool) {
    let mut out = track.clone();
    if out.goal_id.as_deref() != goal_id {
        out = ChallengeTrack {
            goal_id: goal_id.map(str::to_string),
            parks: 0,
            in_park: false,
            capped: false,
            // The consumed marker carries over: a resolution
            // recorded for the old goal must never reset the
            // new goal's track.
            last_resolution_at_ms: out.last_resolution_at_ms,
        };
    }
    if resolution_at_ms > out.last_resolution_at_ms {
        out.last_resolution_at_ms = resolution_at_ms;
        if resolution_done {
            out.parks = 0;
            out.capped = false;
            out.in_park = false;
        }
    }
    let mut became_capped = false;
    if parked_now {
        if !out.in_park {
            out.parks += 1;
            out.in_park = true;
            if out.parks >= 2 && !out.capped {
                out.capped = true;
                became_capped = true;
            }
        }
    } else {
        out.in_park = false;
    }
    (out, became_capped)
}

/// Advance one bot's no-progress accounting for one finished
/// Goal Runner run. Pure over the track. Rules:
///
/// - a different goal starts a fresh track;
/// - a goal that is terminal (done/dropped) or gone, or a run
///   that completed MORE steps than it started with, resets
///   the streak and the cap;
/// - otherwise a run that really ran (`run_counted`: its final
///   status is `done` or `stopped`) extends the streak; two
///   in a row cap the track. Runs that failed, were skipped or
///   were interrupted neither extend nor reset the streak —
///   they say nothing about progress.
pub fn update_progress_track(
    track: &ProgressTrack,
    goal_id: Option<&str>,
    steps_done_start: Option<usize>,
    steps_done_now: Option<usize>,
    goal_terminal_or_gone: bool,
    run_counted: bool,
) -> ProgressTrack {
    let mut out = track.clone();
    if out.goal_id.as_deref() != goal_id {
        out = ProgressTrack {
            goal_id: goal_id.map(str::to_string),
            streak: 0,
            capped: false,
        };
    }
    let progressed = matches!(
        (steps_done_start, steps_done_now),
        (Some(start), Some(now)) if now > start
    );
    if goal_terminal_or_gone || progressed {
        out.streak = 0;
        out.capped = false;
    } else if run_counted {
        out.streak += 1;
        if out.streak >= 2 {
            out.capped = true;
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Config updates (the Goal panel's controls)
// ---------------------------------------------------------------------------

/// A partial config update: absent fields keep their values;
/// `quiet_start`/`quiet_end` are tri-state (None = keep,
/// Some(None) = clear, Some(Some(v)) = set).
#[derive(Debug, Clone, Default)]
pub struct RunnerConfigPatch {
    pub enabled: Option<bool>,
    pub daily_turn_budget: Option<u32>,
    pub daily_token_budget: Option<u64>,
    pub quiet_start: Option<Option<String>>,
    pub quiet_end: Option<Option<String>>,
}

/// Apply a patch to the bot's config on the real store. Budgets
/// are clamped to sane floors; quiet-hour labels that do not
/// parse as HH:MM are cleared rather than stored as a trap.
pub fn update_config(bot_id: &str, patch: RunnerConfigPatch) {
    update_config_at(&boom_home_dir(), bot_id, patch);
}

/// [`update_config`] against the store at `home`, serialized
/// through [`mutate_store_at`].
pub fn update_config_at(home: &Path, bot_id: &str, patch: RunnerConfigPatch) {
    mutate_store_at(home, |store| {
        let config = store.configs.entry(bot_id.to_string()).or_default();
        if let Some(enabled) = patch.enabled {
            config.enabled = enabled;
            if !enabled {
                // Switching the engine off ends any pause episode —
                // there is nothing left to be paused from.
                store.pauses.remove(bot_id);
            }
        }
        if let Some(turns) = patch.daily_turn_budget {
            config.daily_turn_budget = turns.max(1);
        }
        if let Some(tokens) = patch.daily_token_budget {
            config.daily_token_budget = tokens.max(1_000);
        }
        if let Some(start) = patch.quiet_start {
            config.quiet_start = start.filter(|s| parse_hhmm(s).is_some());
        }
        if let Some(end) = patch.quiet_end {
            config.quiet_end = end.filter(|s| parse_hhmm(s).is_some());
        }
        (true, ())
    });
}

// ---------------------------------------------------------------------------
// The decision: pure facts in, Start/Skip out
// ---------------------------------------------------------------------------

/// Everything the scheduler gathered about one bot this tick.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RunnerFacts {
    pub goal_active: bool,
    pub goal_open_steps: u32,
    pub payment_parked: bool,
    /// The bot is blocked on a human check: a challenge-help wait
    /// is in flight on this bot, or its challenge help flag is
    /// still standing in the browser (a wait expired unreleased —
    /// the owner can still clear it, and until they do the engine
    /// must not burn ticks against the wall).
    pub challenge_parked: bool,
    /// Scoped repeat guard: a payment the owner denied during
    /// an autonomous turn stands recorded against the bot's
    /// CURRENT active goal.
    pub denied_parked: bool,
    /// Scoped repeat guard: the bot parked on a human check
    /// twice for the current goal with no real resolution
    /// between the episodes.
    pub challenge_capped: bool,
    /// Scoped repeat guard: two Goal Runner runs in a row for
    /// the current goal finished without completing a step.
    pub no_progress_capped: bool,
    pub turn_running: bool,
    pub in_quiet_hours: bool,
    pub turns_today: u32,
    pub tokens_today: u64,
    pub quota_exhausted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunnerDecision {
    Start,
    /// The reason names are stable: pause episodes and logs key
    /// off them.
    Skip(&'static str),
}

/// The hard stops, in order. A parked payment outranks even a
/// running turn: the pause is the fact the owner must see. A
/// challenge park ranks just below payment and above a running
/// turn for the same reason — when the bot's own continuation
/// turn is the one parked on a human check, "challenge" is the
/// truth the owner needs, not "turn running".
pub fn evaluate(config: &RunnerConfig, facts: &RunnerFacts) -> RunnerDecision {
    if !config.enabled {
        return RunnerDecision::Skip("disabled");
    }
    if !facts.goal_active {
        return RunnerDecision::Skip("no_goal");
    }
    if facts.goal_open_steps == 0 {
        return RunnerDecision::Skip("goal_complete");
    }
    if facts.payment_parked {
        return RunnerDecision::Skip("payment_parked");
    }
    if facts.challenge_parked {
        return RunnerDecision::Skip("challenge_parked");
    }
    // Scoped repeat guard, in order: a denied payment is the
    // owner's explicit decision on THIS goal — it outranks the
    // two soft caps, which outrank the ordinary turn/quiet/
    // budget checks (a capped goal must surface its cap as the
    // pause reason, not hide behind a busy turn).
    if facts.denied_parked {
        return RunnerDecision::Skip("denied_payment");
    }
    if facts.challenge_capped {
        return RunnerDecision::Skip("challenge_capped");
    }
    if facts.no_progress_capped {
        return RunnerDecision::Skip("no_progress");
    }
    if facts.turn_running {
        return RunnerDecision::Skip("turn_running");
    }
    if facts.in_quiet_hours {
        return RunnerDecision::Skip("quiet_hours");
    }
    if facts.turns_today >= config.daily_turn_budget {
        return RunnerDecision::Skip("budget_turns");
    }
    if facts.tokens_today >= config.daily_token_budget {
        return RunnerDecision::Skip("budget_tokens");
    }
    if facts.quota_exhausted {
        return RunnerDecision::Skip("quota_exhausted");
    }
    RunnerDecision::Start
}

// ---------------------------------------------------------------------------
// Time helpers
// ---------------------------------------------------------------------------

/// "22:30" → minutes since midnight. Garbage → None.
pub fn parse_hhmm(text: &str) -> Option<u32> {
    let (h, m) = text.trim().split_once(':')?;
    let h: u32 = h.parse().ok()?;
    let m: u32 = m.parse().ok()?;
    if h > 23 || m > 59 {
        return None;
    }
    Some(h * 60 + m)
}

/// Whether `now_mins` (local minutes since midnight) falls in
/// the configured quiet window. Both ends must be set and
/// distinct; windows may wrap midnight (22:00–07:00).
pub fn in_quiet_hours(config: &RunnerConfig, now_mins: u32) -> bool {
    let (Some(start), Some(end)) = (
        config.quiet_start.as_deref().and_then(parse_hhmm),
        config.quiet_end.as_deref().and_then(parse_hhmm),
    ) else {
        return false;
    };
    if start == end {
        return false;
    }
    if start < end {
        now_mins >= start && now_mins < end
    } else {
        now_mins >= start || now_mins < end
    }
}

/// Local midnight (epoch seconds) of the day containing `now`.
pub fn local_day_start(now: i64) -> i64 {
    use chrono::TimeZone;
    let Some(dt) = chrono::Local.timestamp_opt(now, 0).single() else {
        return now - now.rem_euclid(86_400);
    };
    let Some(midnight) = dt
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .and_then(|naive| chrono::Local.from_local_datetime(&naive).single())
    else {
        return now - now.rem_euclid(86_400);
    };
    midnight.timestamp()
}

fn local_minutes_now() -> u32 {
    use chrono::Timelike;
    let now = chrono::Local::now();
    now.hour() * 60 + now.minute()
}

/// Read the usage ledger at `home` (`usage.jsonl`), skipping
/// corrupt lines exactly as the global reader does. The budget
/// view and its tests read through here so a view built for a
/// given home never mixes another home's ledger in.
fn read_usage_records_at(home: &Path) -> Vec<super::usage::UsageRecord> {
    let Ok(content) = std::fs::read_to_string(home.join("usage.jsonl")) else {
        return Vec::new();
    };
    content
        .lines()
        .filter_map(|l| serde_json::from_str::<super::usage::UsageRecord>(l.trim()).ok())
        .collect()
}

/// Usage-ledger tokens spent by this bot since `day_start`
/// (input + output), from the same append-only ledger the usage
/// views read.
pub fn tokens_today_for_bot(bot_id: &str, day_start: i64) -> u64 {
    tokens_today_for_bot_at(&boom_home_dir(), bot_id, day_start)
}

/// [`tokens_today_for_bot`] against the ledger at `home`. This
/// is the exact total the budget gate in [`evaluate`] compares
/// against `daily_token_budget`: every ledger row of the bot
/// from `day_start` on, whatever kind of turn wrote it.
pub fn tokens_today_for_bot_at(home: &Path, bot_id: &str, day_start: i64) -> u64 {
    read_usage_records_at(home)
        .iter()
        .filter(|r| r.bot_id.as_deref() == Some(bot_id) && r.ts >= day_start)
        .map(|r| r.input_tokens + r.output_tokens)
        .sum()
}

// ---------------------------------------------------------------------------
// Budget view: how much of today's autonomous budget is left
// ---------------------------------------------------------------------------

/// Today's Goal Runner budget for one bot, pre-computed for the
/// owner route and the bot's own `goal_get`: the configured
/// budgets, what the same accounting the budget gate uses says
/// was spent, and the remaining / over amounts derived from
/// them. No field is ever omitted on serialize — a missing key
/// once broke a consumer that read the shape strictly, so this
/// struct carries no `skip_serializing_if`.
///
/// `long_run_tokens_today` is an annotation, NOT a second
/// budget: long-run spend already sits inside `tokens_used`
/// (the ledger total the gate uses), and this field only says
/// how much of that total fell inside a long run's window. It
/// is never subtracted anywhere.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct BudgetView {
    pub enabled: bool,
    pub day_start: i64,
    pub turn_budget: u32,
    pub token_budget: u64,
    pub turns_used: u32,
    pub tokens_used: u64,
    pub turns_remaining: u32,
    pub tokens_remaining: u64,
    pub turns_over: u32,
    pub tokens_over: u64,
    pub long_run_tokens_today: u64,
}

/// The pure budget arithmetic: remaining is the budget minus
/// what was used, floored at zero; over is the mirror image.
/// Split from the store reads so the arithmetic is testable
/// without any ledger on disk.
pub fn budget_view_from(
    config: &RunnerConfig,
    day_start: i64,
    turns_used: u32,
    tokens_used: u64,
    long_run_tokens_today: u64,
) -> BudgetView {
    BudgetView {
        enabled: config.enabled,
        day_start,
        turn_budget: config.daily_turn_budget,
        token_budget: config.daily_token_budget,
        turns_used,
        tokens_used,
        turns_remaining: config.daily_turn_budget.saturating_sub(turns_used),
        tokens_remaining: config.daily_token_budget.saturating_sub(tokens_used),
        turns_over: turns_used.saturating_sub(config.daily_turn_budget),
        tokens_over: tokens_used.saturating_sub(config.daily_token_budget),
        long_run_tokens_today,
    }
}

/// Long-run tokens for one bot today, from in-memory rows: the
/// sum over the bot's usage records at/after `day_start` whose
/// session matches one of the bot's OWN long runs and whose
/// timestamp falls in that run's window for today,
/// `[max(started_at, day_start), ended_at or now]`. Records are
/// scanned ONCE and tested against every window, so a record
/// covered by two overlapping runs of the same session still
/// counts exactly once. The window discipline mirrors
/// `usage_window_at` in `server::shift_reports` (bot + session
/// + inclusive time window over the same ledger).
pub fn long_run_tokens_from_records(
    records: &[super::usage::UsageRecord],
    runs: &[super::long_runs::LongRun],
    bot_id: &str,
    day_start: i64,
    now: i64,
) -> u64 {
    let windows: Vec<(&str, i64, i64)> = runs
        .iter()
        .filter(|r| r.bot_id == bot_id)
        .map(|r| {
            (
                r.session_id.as_str(),
                r.started_at.max(day_start),
                r.ended_at.unwrap_or(now),
            )
        })
        .collect();
    if windows.is_empty() {
        return 0;
    }
    let mut total: u64 = 0;
    for record in records {
        if record.bot_id.as_deref() != Some(bot_id) || record.ts < day_start {
            continue;
        }
        let Some(session_id) = record.session_id.as_deref() else {
            continue;
        };
        let in_any_window = windows.iter().any(|(session, start, end)| {
            *session == session_id && record.ts >= *start && record.ts <= *end
        });
        if in_any_window {
            total = total.saturating_add(record.input_tokens + record.output_tokens);
        }
    }
    total
}

/// [`long_run_tokens_from_records`] against the stores at
/// `home`: the usage ledger and the long-run journal there.
pub fn long_run_tokens_today_at(home: &Path, bot_id: &str, day_start: i64, now: i64) -> u64 {
    let records = read_usage_records_at(home);
    let runs = super::long_runs::load_store_at(home).runs;
    long_run_tokens_from_records(&records, &runs, bot_id, day_start, now)
}

/// The bot's budget view against the stores at `home`, as of
/// `now`. `day_start` is the runner's own local-midnight
/// boundary ([`local_day_start`]), so the view's day is exactly
/// the gate's day. A disabled runner still reports its config
/// budgets and today's usage in full — how a disabled budget is
/// presented is the display's decision, not the view's.
pub fn budget_view_at(home: &Path, bot_id: &str, now: i64) -> BudgetView {
    let day_start = local_day_start(now);
    let store = load_store_at(home);
    let config = store.config_for(bot_id);
    let turns_used = store.turns_today(bot_id, day_start);
    let tokens_used = tokens_today_for_bot_at(home, bot_id, day_start);
    let long_run_tokens = long_run_tokens_today_at(home, bot_id, day_start, now);
    budget_view_from(&config, day_start, turns_used, tokens_used, long_run_tokens)
}

/// [`budget_view_at`] against the real Boom home, as of now.
pub fn budget_view(bot_id: &str) -> BudgetView {
    budget_view_at(&boom_home_dir(), bot_id, now_epoch())
}

/// The quota hard stop applies only to a bot with its OWN
/// provider override: the shared global provider's quota window
/// is not this bot's fact (the daily token budget covers the
/// shared case).
fn quota_exhausted_for(bot: &Bot) -> bool {
    let Some(provider_id) = bot.provider_id.as_deref() else {
        return false;
    };
    let model = bot.model.as_deref().unwrap_or("");
    crate::providers::plan_usage::quota_block(provider_id, model).is_some()
}

// ---------------------------------------------------------------------------
// The continuation turn
// ---------------------------------------------------------------------------

/// The prompt a continuation turn opens with: the goal, only its
/// OPEN steps (numbered as in the goal), and the standing rules —
/// evidence discipline (P4) and the payment rule (a payment
/// parks; the bot must stop there, never work around it).
pub fn continuation_prompt(goal: &BotGoal) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "You are continuing work on your durable goal: \"{}\".\n",
        goal.title
    ));
    if !goal.detail.trim().is_empty() {
        out.push_str(&format!("Goal detail: {}\n", goal.detail.trim()));
    }
    out.push_str("Open steps:\n");
    for (i, step) in goal.steps.iter().enumerate() {
        if !step.done {
            out.push_str(&format!("{}. {}\n", i + 1, step.text));
        }
    }
    out.push_str(
        "Work on the next open step now. Mark a step done only with an evidence pointer \
         (a file path, URL, or tool result you produced this run) via goal_progress. \
         If the work needs a payment, request the payment approval and stop there — \
         never work around a payment. If a page shows a human check (CAPTCHA), \
         web_fetch/web_scrape already flag the owner and wait for them to clear it in \
         the live browser view; if such a result comes back with an unresolved \
         \"help_wait\", stop there and report the human check as the blocker — do not \
         retry around the wall. If everything open is finished, close the goal \
         with goal_progress and summarize what was delivered.",
    );
    out
}

static POLLING: AtomicBool = AtomicBool::new(false);
static RUN_SEQ: AtomicU64 = AtomicU64::new(0);

struct PollGuard;

impl PollGuard {
    fn acquire() -> Option<Self> {
        POLLING
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .ok()
            .map(|_| PollGuard)
    }
}

impl Drop for PollGuard {
    fn drop(&mut self) {
        POLLING.store(false, Ordering::SeqCst);
    }
}

/// The bot's newest recorded help resolution in one sidecar
/// pool-status snapshot: (outcome, at_ms). The snapshot DOES
/// carry `last_help_resolutions` per bot (written by a live-view
/// release carrying a `help_outcome`: "done" | "skipped"), so
/// the challenge track can reset on a real resolution — keyed
/// by `at_ms`, because the sidecar keeps the last resolution
/// indefinitely and a stale one must never reset a later
/// episode (see [`ChallengeTrack::last_resolution_at_ms`]).
fn latest_help_resolution(
    status: &serde_json::Value,
    bot_id: &str,
) -> Option<(String, u64)> {
    status
        .get("last_help_resolutions")
        .and_then(serde_json::Value::as_array)?
        .iter()
        .filter(|r| r.get("bot_id").and_then(serde_json::Value::as_str) == Some(bot_id))
        .max_by_key(|r| r.get("at_ms").and_then(serde_json::Value::as_u64).unwrap_or(0))
        .map(|r| {
            (
                r.get("outcome")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                r.get("at_ms").and_then(serde_json::Value::as_u64).unwrap_or(0),
            )
        })
}

/// Journal one challenge-track advance at `home`: persist the
/// bot's new track and, on the transition into `capped`, the
/// ONE born-settled `skipped` run naming the cap. That run is
/// written to the journal already settled — it never opens a
/// turn and never passes a settle point (`finish_run_at`,
/// `reconcile_at`) — so its shift report is recorded here,
/// right after the journal write and outside the store lock,
/// exactly as the settlers record theirs. Recording upserts
/// by run id, so a reconcile or settle that later touches the
/// same journal can never duplicate the report. The run
/// carries no step snapshot (it opened no turn), so its report
/// follows the legacy shape: no step is credited to it, and
/// the goal's progress is reported as it stands.
fn journal_challenge_track_at(
    home: &Path,
    bot_id: &str,
    goal: &BotGoal,
    now: i64,
    new_track: ChallengeTrack,
    became_capped: bool,
) {
    let cap_run = became_capped.then(|| RunnerRun {
        id: format!(
            "grun_{now}_{}_{}",
            std::process::id(),
            RUN_SEQ.fetch_add(1, Ordering::SeqCst)
        ),
        bot_id: bot_id.to_string(),
        goal_id: goal.id.clone(),
        goal_title: goal.title.clone(),
        session_id: format!("botmsg_{bot_id}"),
        status: "skipped".to_string(),
        started_at: now,
        ended_at: Some(now),
        outcome: Some(
            "The bot parked on a human check (CAPTCHA) twice for this \
             goal without the check being resolved — the Goal Runner \
             will not open more turns for this goal until the owner \
             clears the check in the live browser view and clears \
             this block, or resumes the goal."
                .chars()
                .take(OUTCOME_CHARS)
                .collect(),
        ),
        steps_done_start: None,
        steps_done_at_start: None,
    });
    mutate_store_at(home, |store| {
        store
            .challenge_tracks
            .insert(bot_id.to_string(), new_track.clone());
        if let Some(run) = &cap_run {
            store.runs.push(run.clone());
            store.prune();
        }
        (true, ())
    });
    if let Some(run) = &cap_run {
        super::shift_reports::record_goal_run_at(home, run);
    }
}

/// One scheduler tick of the Goal Runner (spawned from the cron
/// tick like the email / web-change polls; refuses to overlap
/// itself). Per bot: gather facts, evaluate, journal + spawn on
/// Start, maintain the pause episode otherwise.
pub async fn poll_goal_runner(state: &AppState) {
    let Some(_guard) = PollGuard::acquire() else {
        return;
    };
    let home = boom_home_dir();
    let goals_file = home.join("goals.json");
    let now = now_epoch();
    let day_start = local_day_start(now);
    let now_mins = local_minutes_now();
    // Challenge state for the whole tick, fetched ONCE: the
    // sidecar's pool status when a sidecar is running at all
    // (the peek never spawns one — bots that never browsed
    // cannot be challenge-blocked).
    let challenge_status = crate::tools::challenge_help::challenge_status().await;

    for bot in state.storage.list_bots() {
        // Facts come from a FRESH load per bot: this store is
        // shared with finish_run and the owner's config updates,
        // and a snapshot held across the whole tick would clobber
        // their writes when the tick saves (store-race audit V6).
        // The tick's own writes go through mutate_store_at, one
        // serialized cycle per bot.
        let store = load_store_at(&home);
        let config = store.config_for(&bot.id);
        let goal = active_goal_at(&goals_file, &bot.id);
        let challenge_parked = crate::tools::challenge_help::is_waiting_on_challenge_help(
            &bot.id,
        ) || challenge_status.as_ref().is_some_and(|status| {
            crate::tools::challenge_help::standing_challenge_help_in(status, &bot.id)
        });
        // Scoped repeat guard — challenge cap: advance the bot's
        // park-episode accounting for the current goal BEFORE
        // evaluating, so this tick's facts carry the cap. The
        // transition into `capped` journals ONE skipped run
        // naming the cap; later ticks see `capped` already set
        // and journal nothing more.
        let mut challenge_capped = false;
        if let Some(goal) = &goal {
            let (resolution_done, resolution_at_ms) = challenge_status
                .as_ref()
                .and_then(|status| latest_help_resolution(status, &bot.id))
                .map(|(outcome, at_ms)| (outcome == "done", at_ms))
                .unwrap_or((false, 0));
            let track = store
                .challenge_tracks
                .get(&bot.id)
                .cloned()
                .unwrap_or_default();
            let (new_track, became_capped) = update_challenge_track(
                &track,
                Some(&goal.id),
                challenge_parked,
                resolution_done,
                resolution_at_ms,
            );
            challenge_capped = new_track.capped;
            if new_track != track {
                journal_challenge_track_at(
                    &home,
                    &bot.id,
                    goal,
                    now,
                    new_track,
                    became_capped,
                );
            }
        }
        let facts = RunnerFacts {
            goal_active: goal.is_some(),
            goal_open_steps: goal
                .as_ref()
                .map(|g| g.steps.iter().filter(|s| !s.done).count() as u32)
                .unwrap_or(0),
            payment_parked: super::approvals::bot_has_parked_payment(&bot.id),
            challenge_parked,
            denied_parked: goal.as_ref().is_some_and(|g| {
                store.denied_payments.iter().any(|r| {
                    r.bot_id == bot.id && r.goal_id.as_deref() == Some(g.id.as_str())
                })
            }),
            challenge_capped,
            no_progress_capped: goal.as_ref().is_some_and(|g| {
                store.progress_tracks.get(&bot.id).is_some_and(|t| {
                    t.capped && t.goal_id.as_deref() == Some(g.id.as_str())
                })
            }),
            turn_running: state.turn.is_running(&bot_turn_key(&bot.id)),
            in_quiet_hours: in_quiet_hours(&config, now_mins),
            turns_today: store.turns_today(&bot.id, day_start),
            tokens_today: tokens_today_for_bot(&bot.id, day_start),
            quota_exhausted: quota_exhausted_for(&bot),
        };
        match evaluate(&config, &facts) {
            RunnerDecision::Start => {
                let goal = goal.expect("Start implies an active goal");
                let seq = RUN_SEQ.fetch_add(1, Ordering::SeqCst);
                let run = RunnerRun {
                    id: format!("grun_{now}_{}_{seq}", std::process::id()),
                    bot_id: bot.id.clone(),
                    goal_id: goal.id.clone(),
                    goal_title: goal.title.clone(),
                    session_id: format!("botmsg_{}", bot.id),
                    status: "running".to_string(),
                    started_at: now,
                    ended_at: None,
                    outcome: None,
                    steps_done_start: Some(
                        goal.steps.iter().filter(|s| s.done).count(),
                    ),
                    steps_done_at_start: Some(
                        goal.steps
                            .iter()
                            .enumerate()
                            .filter(|(_, step)| step.done)
                            .map(|(i, _)| i as u32)
                            .collect(),
                    ),
                };
                mutate_store_at(&home, |store| {
                    store.runs.push(run.clone());
                    store.prune();
                    store.pauses.remove(&bot.id);
                    (true, ())
                });
                spawn_continuation(state.clone(), bot, goal, run);
            }
            RunnerDecision::Skip(reason) => {
                // Pause episodes exist for the owner-actionable
                // stops. The episode keeps its ORIGINAL `since`
                // while the same reason continues.
                let pause_reason = match reason {
                    "payment_parked" => Some("payment"),
                    "challenge_parked" | "challenge_capped" => Some("challenge"),
                    "denied_payment" => Some("denied"),
                    "no_progress" => Some("no_progress"),
                    "budget_turns" | "budget_tokens" | "quota_exhausted" => Some("budget"),
                    _ => None,
                };
                match pause_reason {
                    Some(reason) => {
                        let title = goal
                            .as_ref()
                            .map(|g| g.title.clone())
                            .unwrap_or_default();
                        mutate_store_at(&home, |store| {
                            match store.pauses.get(&bot.id) {
                                // The episode keeps its ORIGINAL
                                // `since` while the same reason
                                // continues — no write at all.
                                Some(existing) if existing.reason == reason => (false, ()),
                                _ => {
                                    store.pauses.insert(
                                        bot.id.clone(),
                                        RunnerPause {
                                            reason: reason.to_string(),
                                            since: now,
                                            goal_title: title.clone(),
                                        },
                                    );
                                    (true, ())
                                }
                            }
                        });
                    }
                    None => {
                        mutate_store_at(&home, |store| {
                            (store.pauses.remove(&bot.id).is_some(), ())
                        });
                    }
                }
            }
        }
    }
}

/// Run one journaled continuation turn detached, then settle the
/// session plan (parity with chat turns) and journal the verdict.
fn spawn_continuation(state: AppState, bot: Bot, goal: BotGoal, run: RunnerRun) {
    let prompt = continuation_prompt(&goal);
    let session_id = run.session_id.clone();
    let run_id = run.id.clone();
    tokio::spawn(async move {
        // Scoped repeat guard: the turn runs marked as an
        // autonomous Goal Runner turn, so a payment deny inside
        // it is recorded against the goal (see
        // `record_denied_payment`) instead of re-parking forever.
        let outcome = crate::wiring::with_autonomous_turn(
            crate::wiring::AutonomousTurnKind::GoalRunner,
            run_bot_message_turn_full(
                &state,
                &bot,
                &prompt,
                "Goal Runner",
                &session_id,
                None,
                Vec::new(),
            ),
        )
        .await;
        crate::tools::plan::settle_plan(&session_id);
        // Did the turn end with the bot still blocked on a human
        // check? The challenge help flag stays standing after an
        // unreleased wait, so this reads the truth at finish
        // time: the run did not complete its step — the owner
        // clearing the check is what unblocks the goal.
        let challenge_blocked =
            crate::tools::challenge_help::standing_challenge_help(&bot.id).await;
        // Result gate: a clean turn is not a completed goal. The
        // verdict may only claim completion when the goal itself
        // is in a terminal-complete state at finish time.
        let goal_complete =
            goal_terminal_complete(&boom_home_dir(), &bot.id, &run.goal_id);
        finish_run(&run_id, outcome, challenge_blocked, goal_complete);
    });
}

/// Is `goal_id` in a terminal-complete state in the goal store at
/// `home`? True only when the goal record is closed `done`, or
/// still active with every step marked done (the work is finished
/// in substance; the next tick reads zero open steps and stops).
/// A goal that is still active with open steps, was dropped, or
/// cannot be found is NOT complete — a continuation run that ends
/// there must not be reported as a completion.
pub fn goal_terminal_complete(home: &Path, bot_id: &str, goal_id: &str) -> bool {
    let goals_file = home.join("goals.json");
    let Some(goal) = goals_at(&goals_file, bot_id)
        .into_iter()
        .find(|g| g.id == goal_id)
    else {
        return false;
    };
    if goal.status == "done" {
        return true;
    }
    goal.status == "active" && goal.steps.iter().all(|s| s.done)
}

/// The verdict a finished continuation run is journaled with,
/// given the turn outcome and whether the bot is still blocked
/// on a human check. A clean turn that ended on an unresolved
/// challenge is `stopped` with the blocker named — never `done`
/// (the step did not complete) and never `failed` (nothing
/// broke; the owner simply has not cleared the check yet). Any
/// real failure keeps its own verdict.
fn run_verdict(
    outcome: &Result<super::routes::bots::BotTurnOutcome, BotTurnError>,
    challenge_blocked: bool,
) -> (&'static str, Option<String>) {
    if challenge_blocked {
        if let Ok(out) = outcome {
            if out.failure.is_none() && out.watchdog_cut.is_none() {
                let text: String = format!(
                    "Blocked on a human check (CAPTCHA) the owner has not cleared \
                     yet — the goal stays open. The bot's closing message: {}",
                    out.reply.trim()
                )
                .chars()
                .take(OUTCOME_CHARS)
                .collect();
                return ("stopped", Some(text));
            }
        }
    }
    verdict_for_outcome(outcome)
}

fn verdict_for_outcome(
    outcome: &Result<super::routes::bots::BotTurnOutcome, BotTurnError>,
) -> (&'static str, Option<String>) {
    let (status, excerpt): (&str, Option<String>) = match outcome {
        Ok(out) => {
            let text: String = out.reply.chars().take(OUTCOME_CHARS).collect();
            if out.failure.as_deref() == Some("cancelled") {
                ("stopped", Some(text))
            } else if out.watchdog_cut.is_some() {
                (
                    "failed",
                    Some(format!("watchdog cut: {}", out.watchdog_cut.clone().unwrap_or_default())),
                )
            } else if let Some(failure) = &out.failure {
                ("failed", Some(failure.chars().take(OUTCOME_CHARS).collect()))
            } else {
                ("done", Some(text))
            }
        }
        Err(BotTurnError::Busy) => (
            "skipped",
            Some("The bot already had a turn running.".to_string()),
        ),
        Err(BotTurnError::NotConfigured) => {
            ("failed", Some("No LLM provider is configured.".to_string()))
        }
        Err(BotTurnError::Failed(msg)) => {
            ("failed", Some(msg.chars().take(OUTCOME_CHARS).collect()))
        }
        Err(BotTurnError::FailedWithLlm { msg, .. }) => {
            ("failed", Some(msg.chars().take(OUTCOME_CHARS).collect()))
        }
    };
    (status, excerpt)
}

/// [`run_verdict`] behind the result gate: a verdict of `done`
/// is a completion claim, and it stands only when the goal itself
/// is terminal-complete ([`goal_terminal_complete`]). A clean run
/// whose goal is still open is journaled `stopped` with the truth
/// stated — the run ended, the goal did not — so the Tasks feed
/// and the run journal never present unfinished work as finished.
/// Every non-`done` verdict (failed / stopped / skipped) passes
/// through unchanged: the gate only ever withdraws a completion
/// claim, it never manufactures one.
fn run_verdict_gated(
    outcome: &Result<super::routes::bots::BotTurnOutcome, BotTurnError>,
    challenge_blocked: bool,
    goal_complete: bool,
) -> (&'static str, Option<String>) {
    let (status, excerpt) = run_verdict(outcome, challenge_blocked);
    if status != "done" || goal_complete {
        return (status, excerpt);
    }
    let closing = match outcome {
        Ok(out) => out.reply.trim().to_string(),
        Err(_) => String::new(),
    };
    let text: String = format!(
        "This run ended but the goal is still open — it is NOT complete, and \
         nothing is reported as finished. The bot's closing message: {closing}"
    )
    .chars()
    .take(OUTCOME_CHARS)
    .collect();
    ("stopped", Some(text))
}

fn finish_run(
    run_id: &str,
    outcome: Result<super::routes::bots::BotTurnOutcome, BotTurnError>,
    challenge_blocked: bool,
    goal_complete: bool,
) {
    let (status, excerpt) = run_verdict_gated(&outcome, challenge_blocked, goal_complete);
    finish_run_at(&boom_home_dir(), run_id, status, excerpt);
}

/// Settle one journaled run in the store at `home`, serialized
/// through [`mutate_store_at`]. Unknown run ids settle nothing
/// (and save nothing), exactly as the unlocked code did.
///
/// Settling also advances the bot's no-progress track (scoped
/// repeat guard): the run's goal is re-read at finish time and
/// its done-step count compared with the count the run opened
/// with ([`update_progress_track`] holds the rules).
///
/// A settled run also gets its durable shift report
/// (`server::shift_reports`) — generated AFTER the store lock
/// is released, from the settled journal entry, so the report
/// layer's own store reads never nest inside this store's lock.
fn finish_run_at(home: &Path, run_id: &str, status: &str, excerpt: Option<String>) {
    // Progress facts are gathered BEFORE the settle mutation:
    // the run's identity from the journal, the goal's state from
    // goals.json (a read only — no other store is mutated while
    // the goal-runner lock is held).
    let progress = load_store_at(home)
        .runs
        .iter()
        .find(|r| r.id == run_id)
        .map(|run| {
            let goal = goals_at(&home.join("goals.json"), &run.bot_id)
                .into_iter()
                .find(|g| g.id == run.goal_id);
            let (steps_done_now, goal_terminal_or_gone) = match &goal {
                Some(g) => (
                    Some(g.steps.iter().filter(|s| s.done).count()),
                    g.status == "done" || g.status == "dropped",
                ),
                None => (None, true),
            };
            (
                run.bot_id.clone(),
                run.goal_id.clone(),
                run.steps_done_start,
                steps_done_now,
                goal_terminal_or_gone,
            )
        });
    let run_counted = status == "done" || status == "stopped";
    let settled = mutate_store_at(home, |store| {
        let Some(run) = store.runs.iter_mut().find(|r| r.id == run_id) else {
            return (false, None);
        };
        run.ended_at = Some(now_epoch());
        run.status = status.to_string();
        run.outcome = excerpt;
        if let Some((bot_id, goal_id, start, now_steps, terminal_or_gone)) = &progress {
            let track = store
                .progress_tracks
                .get(bot_id)
                .cloned()
                .unwrap_or_default();
            let new_track = update_progress_track(
                &track,
                Some(goal_id),
                *start,
                *now_steps,
                *terminal_or_gone,
                run_counted,
            );
            store.progress_tracks.insert(bot_id.clone(), new_track);
        }
        (true, Some(run.clone()))
    });
    if let Some(run) = settled {
        super::shift_reports::record_goal_run_at(home, &run);
    }
}

/// Cancel a running continuation through the existing turn-cancel
/// signal. False when the run is unknown or no longer running.
pub fn cancel_run(run_id: &str) -> bool {
    let store = load_store();
    let Some(run) = store
        .runs
        .iter()
        .find(|r| r.id == run_id && r.status == "running")
    else {
        return false;
    };
    crate::harness::cancel::request_cancel(&bot_turn_key(&run.bot_id))
}

#[cfg(test)]
#[path = "goal_runner_tests.rs"]
mod tests;
