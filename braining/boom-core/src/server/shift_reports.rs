//! Shift reports: one durable, structured summary per CLOSED
//! autonomous run — a Goal Runner continuation or a
//! work-until-done long run.
//!
//! The facts of an autonomous run already live in durable
//! stores: the run journals (`goal_runner.json`, `long_runs.json`),
//! the goal store (`goals.json`), the usage ledger
//! (`usage.jsonl`), the approval-decision audit
//! (`approval-decisions.jsonl`), and the park registry
//! (`park-questions.json`). What was missing was the synthesis:
//! to answer "what did the bot do while I was away, what did it
//! cost, and what is waiting for me", the owner (or a drill) had
//! to join four stores and two APIs by hand — and a long run's
//! spend appeared in no summary at all. When a run closes, this
//! module aggregates those stores into ONE report and persists
//! it in `shift_reports.json`.
//!
//! Read-and-synthesize ONLY: report generation never changes
//! runner behaviour, never gates a run, and never invents a
//! fact — a field the stores do not carry stays empty and says
//! so. Per-bot isolation holds exactly as for the source
//! stores: a report belongs to one bot, the owner routes check
//! the bot exists, and the bot-facing read (`goal_get`) takes
//! the bot id from the turn context, never from an argument.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::tools::goals::goals_at;
use crate::tools::plan::SessionPlan;

use super::goal_runner::RunnerRun;
use super::long_runs::LongRun;
use super::park_questions;
use super::state::{atomic_write_secret, boom_home_dir, now_epoch};
use super::usage::UsageRecord;

/// Reports kept across the whole roster; the oldest are pruned.
const MAX_REPORTS_KEPT: usize = 300;
/// Excerpt of a long run's end-of-run report kept on the shift
/// report (the full text stays on the long-run journal entry).
const OUTCOME_CHARS: usize = 1_000;
/// Goal title cap for long runs, whose "goal" is the task text.
const TASK_TITLE_CHARS: usize = 200;

pub const RUN_KIND_GOAL_RUNNER: &str = "goal_runner";
pub const RUN_KIND_LONG_RUN: &str = "long_run";

// ---------------------------------------------------------------------------
// Report shape
// ---------------------------------------------------------------------------

/// One goal/plan step this run closed, with its evidence pointer
/// when the store carries one.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ShiftStepClosed {
    /// 1-based step number, as shown in the goal / plan.
    pub n: u32,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
}

/// One step still open at the end of the run. `note` carries the
/// plan-step status for long runs (failed / blocked / in
/// progress); goal steps have no such state and leave it `None`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ShiftStepOpen {
    pub n: u32,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// The goal's overall progress at the end of the run.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ShiftGoalProgress {
    pub done: u32,
    pub total: u32,
    /// The goal's own status (active | done | dropped), or the
    /// run's status for a long run's plan.
    pub status: String,
}

/// One item parked waiting for the owner at the end of the run,
/// projected from the park registry (payment / challenge /
/// question / plan). `id` is the registry record id — the handle
/// the owner's surfaces already resolve parks by.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ShiftPark {
    pub id: String,
    pub kind: String,
    pub tool: String,
    pub text: String,
    pub created_at: i64,
    pub expires_at: i64,
}

/// One approval the owner DENIED during this run's window,
/// projected from the approval-decision audit.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ShiftDeny {
    pub request_id: String,
    pub tool: String,
    pub summary: String,
    pub at: i64,
}

/// The shift report itself. `status` is the run's own final
/// status, verbatim from its journal (done | stopped | failed |
/// skipped | interrupted | budget_exhausted).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ShiftReport {
    pub id: String,
    pub bot_id: String,
    pub run_id: String,
    /// [`RUN_KIND_GOAL_RUNNER`] | [`RUN_KIND_LONG_RUN`]
    pub run_kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal_id: Option<String>,
    pub goal_title: String,
    pub session_id: String,
    pub status: String,
    pub started_at: i64,
    pub ended_at: i64,
    /// Turn records the usage ledger holds for this bot +
    /// session inside the run's window (one per bot turn).
    pub turns: u32,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
    pub steps_closed: Vec<ShiftStepClosed>,
    pub steps_open: Vec<ShiftStepOpen>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal_progress: Option<ShiftGoalProgress>,
    /// Parks standing for this bot when the run closed.
    pub parks_waiting: Vec<ShiftPark>,
    /// Approvals denied inside the run's window.
    pub denies: Vec<ShiftDeny>,
    /// The run spent real turns/tokens but closed no step —
    /// the zero-progress pattern the night-shift drill measured
    /// (a full run re-verifying already-finished work).
    pub zero_progress: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    pub generated_at: i64,
}

// ---------------------------------------------------------------------------
// Store (the park-questions pattern: serialized load→mutate→save)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct ShiftReportStore {
    #[serde(default)]
    reports: Vec<ShiftReport>,
}

fn store_path_at(home: &Path) -> PathBuf {
    home.join("shift_reports.json")
}

fn load_store_at(home: &Path) -> ShiftReportStore {
    std::fs::read_to_string(store_path_at(home))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_store_at(home: &Path, store: &ShiftReportStore) -> Result<(), String> {
    let body = serde_json::to_string_pretty(store)
        .map_err(|e| format!("shift reports encode: {e}"))?;
    atomic_write_secret(home, "shift_reports.json", &body)
        .map(|_| ())
        .map_err(|e| format!("shift reports write: {e}"))
}

static STORE_WRITE_LOCK: Mutex<()> = Mutex::new(());

fn mutate_store_at<T>(home: &Path, f: impl FnOnce(&mut ShiftReportStore) -> (bool, T)) -> T {
    let _guard = STORE_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut store = load_store_at(home);
    let (dirty, out) = f(&mut store);
    if dirty {
        if let Err(e) = save_store_at(home, &store) {
            eprintln!("[boom-core] shift reports save failed: {e}");
        }
    }
    out
}

/// Insert a report, replacing any earlier report for the same
/// run (regeneration — e.g. a reconcile re-close — is idempotent
/// and never duplicates), then prune to the newest
/// [`MAX_REPORTS_KEPT`].
fn upsert_at(home: &Path, report: ShiftReport) {
    mutate_store_at(home, |store| {
        if let Some(existing) = store
            .reports
            .iter_mut()
            .find(|r| r.run_id == report.run_id)
        {
            *existing = report;
        } else {
            store.reports.push(report);
        }
        if store.reports.len() > MAX_REPORTS_KEPT {
            let excess = store.reports.len() - MAX_REPORTS_KEPT;
            store.reports.drain(..excess);
        }
        (true, ())
    });
}

/// One bot's reports at `home`, newest first (by end time, then
/// start time), capped at `limit`.
pub fn list_for_bot_at(home: &Path, bot_id: &str, limit: usize) -> Vec<ShiftReport> {
    let store = load_store_at(home);
    let mut reports: Vec<ShiftReport> = store
        .reports
        .into_iter()
        .filter(|r| r.bot_id == bot_id)
        .collect();
    reports.sort_by_key(|r| std::cmp::Reverse((r.ended_at, r.started_at)));
    reports.truncate(limit);
    reports
}

/// One report by id, scoped to its bot (a report id borrowed
/// from another bot's list resolves nothing here).
pub fn get_at(home: &Path, bot_id: &str, report_id: &str) -> Option<ShiftReport> {
    load_store_at(home)
        .reports
        .into_iter()
        .find(|r| r.bot_id == bot_id && r.id == report_id)
}

/// Drop every report of a bot (bot deletion purge, the
/// price-watch discipline). Returns how many were removed.
pub fn remove_for_bot_at(home: &Path, bot_id: &str) -> usize {
    mutate_store_at(home, |store| {
        let before = store.reports.len();
        store.reports.retain(|r| r.bot_id != bot_id);
        let removed = before - store.reports.len();
        (removed > 0, removed)
    })
}

// ---------------------------------------------------------------------------
// Aggregation from the source stores
// ---------------------------------------------------------------------------

struct UsageWindow {
    turns: u32,
    input_tokens: u64,
    output_tokens: u64,
}

/// Sum the usage ledger at `home` over one run's window: rows
/// for this bot + session with `start <= ts <= end`. Rows are
/// written when a turn ends, and a run settles only after its
/// turn resolves, so the run's own rows land inside the window;
/// the owner's own turns on the same session fall outside it
/// because the per-bot turn lock serializes them around the run.
fn usage_window_at(
    home: &Path,
    bot_id: &str,
    session_id: &str,
    start: i64,
    end: i64,
) -> UsageWindow {
    let mut window = UsageWindow {
        turns: 0,
        input_tokens: 0,
        output_tokens: 0,
    };
    let Ok(content) = std::fs::read_to_string(home.join("usage.jsonl")) else {
        return window;
    };
    for line in content.lines() {
        let Ok(record) = serde_json::from_str::<UsageRecord>(line.trim()) else {
            continue;
        };
        if record.bot_id.as_deref() == Some(bot_id)
            && record.session_id.as_deref() == Some(session_id)
            && record.ts >= start
            && record.ts <= end
        {
            window.turns += 1;
            window.input_tokens += record.input_tokens;
            window.output_tokens += record.output_tokens;
        }
    }
    window
}

/// Approvals the owner denied inside the window, from the
/// decision audit (`approval-decisions.jsonl`). Only the
/// broker's `denied` event counts: a park that died with its
/// turn audits as `turn_ended`, which is not an owner decision,
/// and a timeout audits under its own event — neither is
/// reported as a deny the owner made.
fn denies_in_window_at(
    home: &Path,
    bot_id: &str,
    session_id: &str,
    start: i64,
    end: i64,
) -> Vec<ShiftDeny> {
    let mut denies = Vec::new();
    let Ok(content) = std::fs::read_to_string(home.join("approval-decisions.jsonl")) else {
        return denies;
    };
    for line in content.lines() {
        let Ok(row) = serde_json::from_str::<Value>(line.trim()) else {
            continue;
        };
        let ts = row.get("ts").and_then(Value::as_i64).unwrap_or(0);
        if row.get("event").and_then(Value::as_str) != Some("denied")
            || row.get("bot_id").and_then(Value::as_str) != Some(bot_id)
            || row.get("session_id").and_then(Value::as_str) != Some(session_id)
            || ts < start
            || ts > end
        {
            continue;
        }
        denies.push(ShiftDeny {
            request_id: row
                .get("request_id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            tool: row
                .get("tool")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            summary: row
                .get("summary")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            at: ts,
        });
    }
    denies
}

/// Parks standing for this bot right now, from the park
/// registry — every kind (payment / challenge / question /
/// plan) in one projection, each with the registry id the
/// owner's surfaces resolve it by.
fn parks_for_bot_at(home: &Path, bot_id: &str) -> Vec<ShiftPark> {
    park_questions::list_at(home)
        .into_iter()
        .filter(|r| r.bot_id == bot_id)
        .map(|r| ShiftPark {
            id: r.id,
            kind: r.kind,
            tool: r.tool,
            text: r.text,
            created_at: r.created_at,
            expires_at: r.expires_at,
        })
        .collect()
}

/// The fields every report shares, filled from the ledgers.
fn fill_common(
    report: &mut ShiftReport,
    home: &Path,
    steps_closed: &[ShiftStepClosed],
) {
    let usage = usage_window_at(
        home,
        &report.bot_id,
        &report.session_id,
        report.started_at,
        report.ended_at,
    );
    report.turns = usage.turns;
    report.input_tokens = usage.input_tokens;
    report.output_tokens = usage.output_tokens;
    report.total_tokens = usage.input_tokens + usage.output_tokens;
    report.denies = denies_in_window_at(
        home,
        &report.bot_id,
        &report.session_id,
        report.started_at,
        report.ended_at,
    );
    report.parks_waiting = parks_for_bot_at(home, &report.bot_id);
    report.zero_progress = steps_closed.is_empty() && usage.turns > 0;
    report.generated_at = now_epoch();
}

// ---------------------------------------------------------------------------
// Builders
// ---------------------------------------------------------------------------

/// Build the report for one settled Goal Runner run. Step
/// attribution diffs the goal's state at close against the
/// snapshot the run journaled at start
/// (`RunnerRun::steps_done_at_start`): a step counts as closed
/// BY THIS RUN only when it is done now and was not done then —
/// steps the owner closed in their own turns between runs are
/// never credited to the engine. Runs journaled before the
/// snapshot existed carry `None`: their closed list stays empty
/// rather than guessing, and `goal_progress` still reports the
/// goal's true state.
pub fn build_goal_run_report_at(home: &Path, run: &RunnerRun) -> ShiftReport {
    let ended_at = run.ended_at.unwrap_or(run.started_at);
    let mut report = ShiftReport {
        id: format!("srep_{}", run.id),
        bot_id: run.bot_id.clone(),
        run_id: run.id.clone(),
        run_kind: RUN_KIND_GOAL_RUNNER.to_string(),
        goal_id: Some(run.goal_id.clone()),
        goal_title: run.goal_title.clone(),
        session_id: run.session_id.clone(),
        status: run.status.clone(),
        started_at: run.started_at,
        ended_at,
        turns: 0,
        input_tokens: 0,
        output_tokens: 0,
        total_tokens: 0,
        steps_closed: Vec::new(),
        steps_open: Vec::new(),
        goal_progress: None,
        parks_waiting: Vec::new(),
        denies: Vec::new(),
        zero_progress: false,
        outcome: run.outcome.clone(),
        generated_at: 0,
    };
    let goals_file = home.join("goals.json");
    if let Some(goal) = goals_at(&goals_file, &run.bot_id)
        .into_iter()
        .find(|g| g.id == run.goal_id)
    {
        let snapshot: Option<&[u32]> = run.steps_done_at_start.as_deref();
        let mut done_total = 0u32;
        for (i, step) in goal.steps.iter().enumerate() {
            let n = (i + 1) as u32;
            if step.done {
                done_total += 1;
                let closed_before = snapshot
                    .map(|snap| snap.contains(&(i as u32)))
                    .unwrap_or(true);
                if !closed_before {
                    report.steps_closed.push(ShiftStepClosed {
                        n,
                        text: step.text.clone(),
                        evidence: step.evidence.clone(),
                    });
                }
            } else {
                report.steps_open.push(ShiftStepOpen {
                    n,
                    text: step.text.clone(),
                    note: None,
                });
            }
        }
        report.goal_progress = Some(ShiftGoalProgress {
            done: done_total,
            total: goal.steps.len() as u32,
            status: goal.status.clone(),
        });
    }
    let closed = report.steps_closed.clone();
    fill_common(&mut report, home, &closed);
    if run.steps_done_at_start.is_none() {
        // Legacy run: step attribution is unknown, so the
        // zero-progress flag (which reads the attributed closed
        // list) must not fire on a guess.
        report.zero_progress = false;
    }
    report
}

/// Build the report for one settled work-until-done run. A long
/// run has no goal record: its "goal" is the task text, and its
/// steps are the run's own session plan (settled at finish).
/// Plan steps carry no evidence pointers, so closed steps
/// report `evidence: None` — the run's own end-of-run report
/// (kept as `outcome`, excerpted) is where its account lives.
pub fn build_long_run_report_at(
    home: &Path,
    run: &LongRun,
    plan: Option<&SessionPlan>,
) -> ShiftReport {
    let ended_at = run.ended_at.unwrap_or(run.started_at);
    let mut report = ShiftReport {
        id: format!("srep_{}", run.id),
        bot_id: run.bot_id.clone(),
        run_id: run.id.clone(),
        run_kind: RUN_KIND_LONG_RUN.to_string(),
        goal_id: None,
        goal_title: run.task.chars().take(TASK_TITLE_CHARS).collect(),
        session_id: run.session_id.clone(),
        status: run.status.clone(),
        started_at: run.started_at,
        ended_at,
        turns: 0,
        input_tokens: 0,
        output_tokens: 0,
        total_tokens: 0,
        steps_closed: Vec::new(),
        steps_open: Vec::new(),
        goal_progress: None,
        parks_waiting: Vec::new(),
        denies: Vec::new(),
        zero_progress: false,
        outcome: run
            .report
            .as_ref()
            .map(|text| text.chars().take(OUTCOME_CHARS).collect()),
        generated_at: 0,
    };
    if let Some(plan) = plan {
        let mut done_total = 0u32;
        for (i, step) in plan.steps.iter().enumerate() {
            let n = (i + 1) as u32;
            if step.status == "done" {
                done_total += 1;
                report.steps_closed.push(ShiftStepClosed {
                    n,
                    text: step.text.clone(),
                    evidence: None,
                });
            } else {
                report.steps_open.push(ShiftStepOpen {
                    n,
                    text: step.text.clone(),
                    note: Some(step.status.clone()),
                });
            }
        }
        report.goal_progress = Some(ShiftGoalProgress {
            done: done_total,
            total: plan.steps.len() as u32,
            status: run.status.clone(),
        });
    }
    let closed = report.steps_closed.clone();
    fill_common(&mut report, home, &closed);
    report
}

// ---------------------------------------------------------------------------
// Recording (called by the run settlers; never fails the settle)
// ---------------------------------------------------------------------------

/// Generate + persist the report for a settled Goal Runner run.
pub fn record_goal_run_at(home: &Path, run: &RunnerRun) {
    let report = build_goal_run_report_at(home, run);
    upsert_at(home, report);
}

/// Generate + persist the report for a settled long run.
pub fn record_long_run_at(home: &Path, run: &LongRun, plan: Option<&SessionPlan>) {
    let report = build_long_run_report_at(home, run, plan);
    upsert_at(home, report);
}

// ---------------------------------------------------------------------------
// Production wrappers (the process-global $BOOM_HOME store)
// ---------------------------------------------------------------------------

pub fn record_goal_run(run: &RunnerRun) {
    record_goal_run_at(&boom_home_dir(), run);
}

pub fn record_long_run(run: &LongRun, plan: Option<&SessionPlan>) {
    record_long_run_at(&boom_home_dir(), run, plan);
}

pub fn list_for_bot(bot_id: &str, limit: usize) -> Vec<ShiftReport> {
    list_for_bot_at(&boom_home_dir(), bot_id, limit)
}

#[cfg(test)]
#[path = "shift_reports_tests.rs"]
mod tests;
