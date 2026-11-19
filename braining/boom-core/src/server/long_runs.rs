//! P2 — work-until-done: a long-budget turn mode for ONE
//! user-assigned task.
//!
//! A normal bot turn is capped (a handful of model steps, an
//! 8-minute watchdog). Some tasks — reorganize this folder,
//! research and write the report, migrate the notes — need a bot
//! to keep working for an hour or more. A long run gives ONE task
//! a 60–120 minute budget: the turn runs through the ordinary bot
//! dispatch (same per-bot lock, same broker, same plan/goal
//! context), but with a per-turn budget override installed (more
//! steps, a watchdog total cap equal to the budget — see
//! `wiring::TurnBudgetOverride`), so the loop's existing
//! compaction carries it across context limits.
//!
//! A long run is a real turn on a real session (the bot's DM by
//! default), so its PlanCard and history are exactly where the
//! owner already looks; its journal entry here feeds the Tasks
//! feed and the end-of-run report. Stop rides the existing
//! cancellation path (the same signal the desktop Stop button
//! sends); the budget deadline uses that same signal, so a
//! budget-ended run stops politely at a step boundary instead of
//! being dropped mid-tool-call.
//!
//! A payment park PAUSES the run in place: the broker's wait
//! freezes the watchdog, so the run holds until the owner decides
//! (or the park's own timeout denies that one call and the run
//! continues) — the run is never killed by a payment.
//!
//! A challenge park (CAPTCHA Direction 1) is accounted just as
//! honestly: while the bot waits for the owner to clear a human
//! check in its live browser view, the watchdog's clocks freeze
//! (the park oracle knows the challenge wait) AND this module's
//! own budget timer accumulates only unparked time — parked
//! minutes are the owner's, never billed as working time. If the
//! wait expires unreleased, the run ends `stopped` with
//! `blocked_on_challenge` set and the blocker named in its
//! report; the task is unfinished, never reported done.
//!
//! Honest scope: like the Goal Runner, a long run lives only
//! while Boom runs; a restart reconciles it to `interrupted`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::routes::bots::{run_bot_message_turn_full, BotTurnError};
use super::state::{boom_home_dir, bot_turn_key, now_epoch, AppState, Bot};
use crate::tools::plan::SessionPlan;

/// The supported budget band, minutes (the brief's 60–120).
pub const MIN_BUDGET_MINS: u32 = 60;
pub const MAX_BUDGET_MINS: u32 = 120;
pub const DEFAULT_BUDGET_MINS: u32 = 90;
/// Journal cap: oldest finished runs are pruned past this.
const MAX_RUNS_KEPT: usize = 100;
const REPORT_CHARS: usize = 4_000;

/// Clamp a requested budget into the supported band.
pub fn clamp_budget_mins(mins: u32) -> u32 {
    mins.clamp(MIN_BUDGET_MINS, MAX_BUDGET_MINS)
}

/// The per-turn overrides a long run installs: roughly three
/// model steps a minute, and a watchdog total cap equal to the
/// budget (the no-progress window keeps its default — a run that
/// makes no progress for 150s is stuck, not "working longer").
pub fn budget_override(budget_mins: u32) -> crate::wiring::TurnBudgetOverride {
    crate::wiring::TurnBudgetOverride {
        max_turns: Some((budget_mins as usize * 3).max(30)),
        watchdog_total_secs: Some(budget_mins as u64 * 60),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LongRun {
    pub id: String,
    pub bot_id: String,
    pub session_id: String,
    pub task: String,
    pub budget_mins: u32,
    /// running | done | failed | stopped | budget_exhausted |
    /// interrupted
    pub status: String,
    pub started_at: i64,
    #[serde(default)]
    pub ended_at: Option<i64>,
    #[serde(default)]
    pub report: Option<String>,
    /// The run ended blocked on a human check the owner has not
    /// cleared (CAPTCHA Direction 1). Durable so the Initiative
    /// surface can project the unfinished-work signal from the
    /// journal long after the run ended.
    #[serde(default)]
    pub blocked_on_challenge: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LongRunStore {
    #[serde(default)]
    pub runs: Vec<LongRun>,
}

impl LongRunStore {
    pub fn running_for_bot(&self, bot_id: &str) -> Option<&LongRun> {
        self.runs
            .iter()
            .find(|r| r.bot_id == bot_id && r.status == "running")
    }

    fn prune(&mut self) {
        if self.runs.len() > MAX_RUNS_KEPT {
            let excess = self.runs.len() - MAX_RUNS_KEPT;
            self.runs.drain(..excess);
        }
    }
}

fn store_path_at(home: &Path) -> PathBuf {
    home.join("long_runs.json")
}

pub fn load_store_at(home: &Path) -> LongRunStore {
    std::fs::read_to_string(store_path_at(home))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save_store_at(home: &Path, store: &LongRunStore) -> Result<(), String> {
    let body = serde_json::to_string_pretty(store)
        .map_err(|e| format!("long run store encode: {e}"))?;
    std::fs::write(store_path_at(home), body)
        .map_err(|e| format!("long run store write: {e}"))
}

pub fn load_store() -> LongRunStore {
    load_store_at(&boom_home_dir())
}

pub fn save_store(store: &LongRunStore) -> Result<(), String> {
    save_store_at(&boom_home_dir(), store)
}

/// Serializes every load→mutate→save cycle on the long-run store
/// (store-race audit V7). `long_runs.json` is written by
/// `start_long_run` (route task) and by `finish_run` from each
/// run's own executor task; two runs finishing in the same moment
/// each loaded the same snapshot, and the last save silently left
/// the other run's completion unrecorded — it would read
/// "running" until the next boot reconcile. Every mutation now
/// runs through [`mutate_store_at`]: lock → load → mutate → save
/// (only when the mutation reports itself dirty). The closure
/// must touch ONLY this store, so no cross-store lock cycle
/// exists.
static STORE_WRITE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn store_write_lock() -> std::sync::MutexGuard<'static, ()> {
    STORE_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// One serialized read-modify-write on the store at `home`. The
/// closure returns `(dirty, out)`; the store is persisted only
/// when `dirty` is true.
fn mutate_store_at<T>(home: &Path, f: impl FnOnce(&mut LongRunStore) -> (bool, T)) -> T {
    let _guard = store_write_lock();
    let mut store = load_store_at(home);
    let (dirty, out) = f(&mut store);
    if dirty {
        if let Err(e) = save_store_at(home, &store) {
            eprintln!("[boom-core] long run store save failed: {e}");
        }
    }
    out
}

/// Boot reconciliation (same pattern as the subagent job store
/// and the Goal Runner): a run the previous process left
/// `running` becomes `interrupted`, with a report saying so.
pub fn reconcile_at(home: &Path) -> bool {
    let now = now_epoch();
    let interrupted = mutate_store_at(home, |store| {
        let mut settled = Vec::new();
        for run in store.runs.iter_mut() {
            if run.status == "running" {
                run.status = "interrupted".to_string();
                run.ended_at = Some(now);
                run.report = Some(
                    "Boom restarted while this run was in progress; the run did not resume."
                        .to_string(),
                );
                settled.push(run.clone());
            }
        }
        let changed = !settled.is_empty();
        (changed, settled)
    });
    // A reconciled run closed too — it gets its shift report
    // like any other settled run (no plan survives a restart,
    // so the report's step lists stay empty rather than
    // guessing; generated outside the lock).
    for run in &interrupted {
        super::shift_reports::record_long_run_at(home, run, None);
    }
    !interrupted.is_empty()
}

pub fn reconcile_long_runs() {
    reconcile_at(&boom_home_dir());
}

/// All journaled runs, newest first (Tasks feed read).
pub fn list_runs() -> Vec<LongRun> {
    let mut runs = load_store().runs;
    runs.reverse();
    runs
}

/// One bot's runs, newest first (Goal panel read).
pub fn list_runs_for_bot(bot_id: &str) -> Vec<LongRun> {
    list_runs()
        .into_iter()
        .filter(|r| r.bot_id == bot_id)
        .collect()
}

// ---------------------------------------------------------------------------
// Execution
// ---------------------------------------------------------------------------

static RUN_COUNTER: AtomicU64 = AtomicU64::new(0);

fn new_run_id(now: i64) -> String {
    let n = RUN_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("lrun_{now}_{}_{n}", std::process::id())
}

/// The opening prompt: the owner's task, framed as a
/// work-until-done assignment (plan first, keep the plan current,
/// evidence discipline, payment rule).
pub fn long_run_prompt(task: &str, budget_mins: u32) -> String {
    format!(
        "{task}\n\n\
         This is a work-until-done assignment: you have up to {budget_mins} minutes \
         for it. Start by publishing a plan with update_plan, then work the steps \
         in order, keeping the plan current as you go (mark steps done as they \
         finish; note blockers on the step instead of silently skipping). If a \
         step needs a payment, request the payment approval and wait for the \
         owner — never work around it. If a page shows a human check (CAPTCHA), \
         web_fetch/web_scrape already flag the owner and wait for them to clear \
         it in the live browser view (that waiting time does not consume this \
         budget); if such a result comes back with an unresolved \"help_wait\", \
         stop there and report the human check as the blocker — do not retry \
         around the wall. Finish with a summary of what was \
         accomplished and what remains, if anything."
    )
}

/// Await until `budget` of UNPARKED time has accumulated,
/// sampling the park probe every `tick`. Time the bot spends
/// parked on a challenge-help wait is the owner's time, not
/// working time, so it never counts against a work-until-done
/// budget (budget honesty, CAPTCHA Direction 1). The probe is
/// injected so the accounting is unit-testable at millisecond
/// scale; production passes the challenge-wait registry.
async fn budget_deadline(
    budget: std::time::Duration,
    tick: std::time::Duration,
    parked: impl Fn() -> bool,
) {
    let mut consumed = std::time::Duration::ZERO;
    while consumed < budget {
        tokio::time::sleep(tick).await;
        if !parked() {
            consumed += tick;
        }
    }
}

/// Start a long run for one bot. The caller (the route) has
/// already validated the bot, the task text, and that the bot is
/// free; this records the run and spawns its detached executor.
pub fn start_long_run(
    state: &AppState,
    bot: &Bot,
    task: &str,
    budget_mins: u32,
    session_id: &str,
) -> LongRun {
    let budget_mins = clamp_budget_mins(budget_mins);
    let run = LongRun {
        id: new_run_id(now_epoch()),
        bot_id: bot.id.clone(),
        session_id: session_id.to_string(),
        task: task.to_string(),
        budget_mins,
        status: "running".to_string(),
        started_at: now_epoch(),
        ended_at: None,
        report: None,
        blocked_on_challenge: false,
    };
    let home = boom_home_dir();
    mutate_store_at(&home, |store| {
        store.runs.push(run.clone());
        store.prune();
        (true, ())
    });

    let state = state.clone();
    let bot = bot.clone();
    let run_id = run.id.clone();
    let session = session_id.to_string();
    let prompt = long_run_prompt(task, budget_mins);
    tokio::spawn(async move {
        // Budget deadline: when it fires, cancel through the SAME
        // signal the owner's Stop uses, so the turn ends politely
        // at a step boundary and can report itself. The deadline
        // accumulates only UNPARKED time: minutes spent waiting
        // for the owner to clear a human check are not working
        // time and never consume the budget.
        let budget_hit = Arc::new(AtomicBool::new(false));
        let timer = {
            let budget_hit = budget_hit.clone();
            let cancel_key = bot_turn_key(&bot.id);
            let timer_bot = bot.id.clone();
            tokio::spawn(async move {
                budget_deadline(
                    std::time::Duration::from_secs(budget_mins as u64 * 60),
                    std::time::Duration::from_secs(5),
                    || {
                        crate::tools::challenge_help::is_waiting_on_challenge_help(
                            &timer_bot,
                        )
                    },
                )
                .await;
                budget_hit.store(true, Ordering::SeqCst);
                crate::harness::cancel::request_cancel(&cancel_key);
                crate::harness::cancel::request_cancel_pending(&cancel_key);
            })
        };
        // Scoped repeat guard: a long run is autonomous work —
        // its turn carries the autonomous scope (loop guard
        // enforced under a shadow setting, sticky payment denial
        // in the broker) alongside the budget override.
        let outcome = crate::wiring::with_autonomous_turn(
            crate::wiring::AutonomousTurnKind::LongRun,
            crate::wiring::with_turn_budget(
                budget_override(budget_mins),
                run_bot_message_turn_full(
                    &state,
                    &bot,
                    &prompt,
                    "Work until done",
                    &session,
                    None,
                    Vec::new(),
                ),
            ),
        )
        .await;
        timer.abort();
        // Settle the plan like a chat turn end, then read it back
        // for the report.
        crate::tools::plan::settle_plan(&session);
        let plan = crate::tools::plan::load_plan(&session);
        // Did the run end with the bot still blocked on a human
        // check? The challenge help flag stays standing after an
        // unreleased wait, so this reads the truth at finish
        // time.
        let challenge_blocked =
            crate::tools::challenge_help::standing_challenge_help(&bot.id).await;
        finish_run(
            &run_id,
            outcome,
            budget_hit.load(Ordering::SeqCst),
            plan.as_ref(),
            challenge_blocked,
        );
    });
    run
}

/// Stop a running long run through the existing cancellation
/// path. Returns false when the run is unknown or finished.
pub fn stop_run(run_id: &str) -> bool {
    let store = load_store();
    let Some(run) = store
        .runs
        .iter()
        .find(|r| r.id == run_id && r.status == "running")
    else {
        return false;
    };
    let key = bot_turn_key(&run.bot_id);
    crate::harness::cancel::request_cancel(&key)
        || crate::harness::cancel::request_cancel_pending(&key)
}

/// The end-of-run report, generated from the SETTLED plan (the
/// same record the PlanCard renders) plus the turn's own outcome —
/// no extra model call, nothing invented.
pub fn build_report(
    run: &LongRun,
    status: &str,
    final_message: Option<&str>,
    plan: Option<&SessionPlan>,
) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "Work-until-done run — {status} (budget {} minutes).\nTask: {}\n",
        run.budget_mins, run.task
    ));
    match plan {
        Some(plan) if !plan.steps.is_empty() => {
            let done = plan.steps.iter().filter(|s| s.status == "done").count();
            out.push_str(&format!(
                "Plan: {done}/{} steps done.\n",
                plan.steps.len()
            ));
            for (i, step) in plan.steps.iter().enumerate() {
                let mark = match step.status.as_str() {
                    "done" => "done",
                    "failed" => "FAILED",
                    "blocked" => "blocked",
                    "in_progress" => "in progress",
                    _ => "not started",
                };
                out.push_str(&format!("{}. [{mark}] {}", i + 1, step.text));
                if let Some(error) = &step.error {
                    if !error.trim().is_empty() {
                        out.push_str(&format!(" — {error}"));
                    }
                }
                out.push('\n');
            }
        }
        _ => out.push_str("Plan: no plan was published for this run.\n"),
    }
    if let Some(msg) = final_message {
        let msg = msg.trim();
        if !msg.is_empty() {
            out.push_str(&format!(
                "The bot's closing message:\n{}",
                msg.chars().take(1_500).collect::<String>()
            ));
        }
    }
    out.chars().take(REPORT_CHARS).collect()
}

/// The verdict a finished long run is journaled with:
/// `(status, closing message, blocked_on_challenge)`. A clean
/// turn that ended on an unresolved human check is `stopped`
/// with the blocked marker — never `done` (the task is
/// unfinished) and never `failed` (nothing broke). A budget
/// cancel or any real failure keeps its own verdict: the blocked
/// reading only ever replaces the `done` outcome.
fn long_run_verdict<'a>(
    outcome: &'a Result<super::routes::bots::BotTurnOutcome, BotTurnError>,
    budget_hit: bool,
    challenge_blocked: bool,
) -> (&'static str, Option<&'a str>, bool) {
    match outcome {
        Ok(out) => {
            if out.failure.as_deref() == Some("cancelled") {
                if budget_hit {
                    ("budget_exhausted", Some(out.reply.as_str()), false)
                } else {
                    ("stopped", Some(out.reply.as_str()), false)
                }
            } else if out.watchdog_cut.is_some() || out.failure.is_some() {
                ("failed", Some(out.reply.as_str()), false)
            } else if challenge_blocked {
                ("stopped", Some(out.reply.as_str()), true)
            } else {
                ("done", Some(out.reply.as_str()), false)
            }
        }
        Err(BotTurnError::Busy) => (
            "failed",
            Some("The bot already had a turn running."),
            false,
        ),
        Err(BotTurnError::NotConfigured) => {
            ("failed", Some("No LLM provider is configured."), false)
        }
        Err(BotTurnError::Failed(msg)) => ("failed", Some(msg.as_str()), false),
        Err(BotTurnError::FailedWithLlm { msg, .. }) => ("failed", Some(msg.as_str()), false),
    }
}

fn finish_run(
    run_id: &str,
    outcome: Result<super::routes::bots::BotTurnOutcome, BotTurnError>,
    budget_hit: bool,
    plan: Option<&SessionPlan>,
    challenge_blocked: bool,
) {
    let home = boom_home_dir();
    let (status, final_message, blocked) =
        long_run_verdict(&outcome, budget_hit, challenge_blocked);
    let settled = mutate_store_at(&home, |store| {
        let Some(run) = store.runs.iter_mut().find(|r| r.id == run_id) else {
            return (false, None);
        };
        run.ended_at = Some(now_epoch());
        run.status = status.to_string();
        run.blocked_on_challenge = blocked;
        let mut report = build_report(run, status, final_message, plan);
        if blocked {
            report.push_str(
                "Blocker: a human check (CAPTCHA) on this bot's browser was not \
                 cleared by the owner, so the run stopped there and the task \
                 remains unfinished. The bot stays flagged in its live browser \
                 view — clearing the check there unblocks the work.\n",
            );
        }
        run.report = Some(report.chars().take(REPORT_CHARS).collect());
        (true, Some(run.clone()))
    });
    // The run's durable shift report, generated after the store
    // lock is released (the report layer reads other stores).
    if let Some(run) = settled {
        super::shift_reports::record_long_run_at(&home, &run, plan);
    }
}

#[cfg(test)]
#[path = "long_runs_tests.rs"]
mod tests;
