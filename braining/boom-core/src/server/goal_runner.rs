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
}

/// A bot's current pause episode: the engine wants to work but a
/// hard stop holds it. `since` is when the episode STARTED — a
/// continuing episode keeps its original stamp (P5's dedupe pins
/// it; re-stamping every tick would mint a new event each 30s).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RunnerPause {
    /// "payment" | "budget" | "challenge"
    pub reason: String,
    pub since: i64,
    pub goal_title: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GoalRunnerStore {
    #[serde(default)]
    pub configs: HashMap<String, RunnerConfig>,
    #[serde(default)]
    pub runs: Vec<RunnerRun>,
    #[serde(default)]
    pub pauses: HashMap<String, RunnerPause>,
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
    mutate_store_at(home, |store| {
        let mut changed = false;
        for run in store.runs.iter_mut() {
            if run.status == "running" {
                run.status = "interrupted".to_string();
                run.ended_at = Some(now);
                run.outcome = Some(
                    "Boom restarted while this continuation turn was running.".to_string(),
                );
                changed = true;
            }
        }
        (changed, changed)
    })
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

/// Usage-ledger tokens spent by this bot since `day_start`
/// (input + output), from the same append-only ledger the usage
/// views read.
pub fn tokens_today_for_bot(bot_id: &str, day_start: i64) -> u64 {
    super::usage::read_records()
        .iter()
        .filter(|r| r.bot_id.as_deref() == Some(bot_id) && r.ts >= day_start)
        .map(|r| r.input_tokens + r.output_tokens)
        .sum()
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
        let facts = RunnerFacts {
            goal_active: goal.is_some(),
            goal_open_steps: goal
                .as_ref()
                .map(|g| g.steps.iter().filter(|s| !s.done).count() as u32)
                .unwrap_or(0),
            payment_parked: super::approvals::bot_has_parked_payment(&bot.id),
            challenge_parked: crate::tools::challenge_help::is_waiting_on_challenge_help(
                &bot.id,
            ) || challenge_status.as_ref().is_some_and(|status| {
                crate::tools::challenge_help::standing_challenge_help_in(status, &bot.id)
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
                    "challenge_parked" => Some("challenge"),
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
        let outcome = run_bot_message_turn_full(
            &state,
            &bot,
            &prompt,
            "Goal Runner",
            &session_id,
            None,
            Vec::new(),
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
fn finish_run_at(home: &Path, run_id: &str, status: &str, excerpt: Option<String>) {
    mutate_store_at(home, |store| {
        let Some(run) = store.runs.iter_mut().find(|r| r.id == run_id) else {
            return (false, ());
        };
        run.ended_at = Some(now_epoch());
        run.status = status.to_string();
        run.outcome = excerpt;
        (true, ())
    });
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
