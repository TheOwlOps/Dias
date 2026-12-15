//! Initiative-lite: ONE proactive suggestion card per conversation,
//! grown only from durable, already-recorded trouble signals.
//!
//! The bot "offers first" — a proactive suggestion, offered
//! before the owner asks. Dias's lite version keeps the offer and
//! drops everything that would make it noisy or unaccountable:
//!
//! - **Signals are facts, not speculation.** A suggestion is
//!   materialized only from records the system already persists: a
//!   background subagent job that FAILED, was INTERRUPTED by a
//!   restart, or finished with a `partial`/`unstructured` report; or
//!   a routine whose latest recorded run errored (or that
//!   auto-disabled after repeated failures) — with a distinct
//!   reconnect card when the failure is auth-class (Q6-B: the
//!   connector lost its sign-in, so reconnecting, not a fix, is
//!   the unblocking step). No extra model call, no
//!   transcript scraping, no speculation about what the owner
//!   "might" want.
//! - **Primary Bot signals (P3).** Two more fact-grown signals ride
//!   this same machinery for the roster's designated primary bot: a
//!   DM it delegated has finished (one card per DM, ever), and one
//!   teammate has timed out repeatedly (one card per episode). The
//!   primary gets NO exception from the gates below — the signals
//!   are gathered only for the designated primary, attach only to
//!   its canonical DM conversation, and surface only when
//!   Initiative is enabled for it exactly like every other bot
//!   (design §10.2-S1: the default stays OFF). In-conversation turn-end suggestions are
//!   deliberately OUT of this slice: they would need either a second
//!   model call per turn or fragile heuristics over tool results.
//! - **Lazy materialization.** Nothing is generated in the
//!   background. When the owner opens (or is sitting in) a bot's
//!   chat, the suggestions route evaluates the signals for that
//!   conversation and materializes at most one card.
//! - **Rate limit.** At most one suggestion is surfaced per
//!   conversation per day-part (night/morning/afternoon/evening,
//!   local time). A still-pending card is that conversation's one
//!   suggestion until it is decided; dismissing or accepting uses
//!   up the day-part's slot too, so a conversation can never be
//!   drip-fed cards.
//! - **Dismiss memory.** A dismissed (or accepted) suggestion's
//!   `dedupe_key` is remembered forever: the same source event
//!   never produces a card twice. (A routine failing AGAIN is a
//!   new event — its dedupe key carries the run time.)
//! - **Never executes.** The module has no path to running
//!   anything. Accept only records the decision; the desktop then
//!   sends the suggestion's `prompt` through the ordinary message
//!   route, so an accepted suggestion is a completely normal turn
//!   (payment-shaped work still parks for approval, per the
//!   standing payments-only policy). Suggestions are never sent
//!   to channels, other people, or other bots.
//! - **Off switches that actually switch off.** A global default
//!   (kv `settings.initiative`) plus a per-bot override on the bot
//!   record, both settable in the bot's panel, and either one
//!   fully disables it. The global default is **OFF** (opt-in):
//!   noise is this feature's hard problem, so a proactive surface
//!   earns its way on per owner, not by default.

use std::path::{Path, PathBuf};

use chrono::TimeZone;
use serde::{Deserialize, Serialize};

use crate::harness::subagent::{JobStatus, SubagentJob};
use crate::tools::cron::{is_auth_failure, CronJob, CronOutcomeStatus};

// ---------------------------------------------------------------------------
// Config (kv `settings.initiative`) — the `attention` pattern.
// ---------------------------------------------------------------------------

/// The pinned config, stored as JSON under the kv key
/// `settings.initiative`. Absent key = [`InitiativeConfig::default`]:
/// disabled (opt-in — see the module docs for why).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InitiativeConfig {
    #[serde(default)]
    pub enabled: bool,
}

impl Default for InitiativeConfig {
    fn default() -> Self {
        Self { enabled: false }
    }
}

/// Parse the stored kv value. Returns the config plus whether the
/// stored value was present-but-unusable (bad JSON): unusable values
/// are treated as absent (defaults), mirroring `attention`.
pub fn config_from_raw(raw: Option<&str>) -> (InitiativeConfig, bool) {
    let Some(raw) = raw else {
        return (InitiativeConfig::default(), false);
    };
    match serde_json::from_str::<InitiativeConfig>(raw) {
        Ok(config) => (config, false),
        _ => (InitiativeConfig::default(), true),
    }
}

/// Whether suggestions may surface for `bot`: the per-bot override
/// when the owner set one, else the global default.
pub fn effective_enabled(config: &InitiativeConfig, bot_override: Option<bool>) -> bool {
    bot_override.unwrap_or(config.enabled)
}

// ---------------------------------------------------------------------------
// Day-parts (rate-limit windows)
// ---------------------------------------------------------------------------

/// The rate-limit window key for an epoch second: local calendar
/// date + day-part index (0 = 00–06 night, 1 = 06–12 morning,
/// 2 = 12–18 afternoon, 3 = 18–24 evening). Two moments share a
/// window iff their keys are equal.
pub fn day_part_key(epoch_secs: i64) -> String {
    use chrono::Timelike;
    let local = chrono::Local
        .timestamp_opt(epoch_secs, 0)
        .single()
        .unwrap_or_else(|| chrono::Local.timestamp_opt(0, 0).single().unwrap());
    let part = local.hour() / 6;
    format!("{}#{part}", local.format("%Y-%m-%d"))
}

// ---------------------------------------------------------------------------
// Suggestions + their durable store (`$DIAS_HOME/initiative.json`)
// ---------------------------------------------------------------------------

/// How old a signal may be and still count as an "obvious next
/// step" (7 days). Older trouble is history, not a suggestion.
pub const SIGNAL_MAX_AGE_S: i64 = 7 * 86_400;
/// Chars of a job/routine excerpt kept on a card.
const EXCERPT_CHARS: usize = 300;

/// Which durable signal produced a suggestion.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SuggestionKind {
    /// A background subagent job reached `failed`.
    JobFailed,
    /// A background subagent job was interrupted by a restart.
    JobInterrupted,
    /// A background subagent job finished with a partial or
    /// unstructured report — its result was never confirmed.
    JobPartial,
    /// A routine's latest recorded run errored (or the routine
    /// auto-disabled after consecutive failures).
    RoutineFailing,
    /// Q6-B: a routine's latest recorded run failed because its
    /// connector lost its sign-in (see
    /// [`crate::tools::cron::is_auth_failure`]) — the routine
    /// cannot succeed again until the owner reconnects the
    /// connector. A distinct card from [`Self::RoutineFailing`]
    /// so the owner sees at a glance that reconnecting, not a
    /// fix, is the unblocking step.
    RoutineReconnect,
    /// P5: this conversation's durable plan still has open steps.
    PlanUnfinished,
    /// P5: the bot's Goal Runner is paused (payment park, the
    /// daily budget ran out, or a human check is waiting for the
    /// owner in the bot's browser).
    GoalRunnerPaused,
    /// A work-until-done long run ended blocked on a human check
    /// (CAPTCHA) the owner has not cleared — the task is
    /// unfinished and the unblocking step is the owner's.
    RunBlockedOnChallenge,
    /// Primary Bot P3: a DM the primary delegated has finished
    /// (replied / timeout / failed) — the result is already in the
    /// primary's context via the DM-results return path, so the
    /// offer is to synthesize a report for the owner.
    PrimaryDmDone,
    /// Primary Bot P3: one teammate has timed out repeatedly when
    /// the primary handed it work — the offer is to check on it.
    PrimaryDmTimeouts,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SuggestionStatus {
    Pending,
    Accepted,
    Dismissed,
}

/// One suggestion card, as persisted and as served to the desktop.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Suggestion {
    pub id: String,
    pub bot_id: String,
    pub session_id: String,
    pub kind: SuggestionKind,
    /// Identifies the SOURCE EVENT. Remembered forever once
    /// decided, so the same event never produces a second card.
    pub dedupe_key: String,
    pub title: String,
    pub detail: String,
    /// The exact user-message text Accept sends as a normal turn.
    pub prompt: String,
    pub created_at: i64,
    pub status: SuggestionStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_at: Option<i64>,
}

impl Suggestion {
    /// The wire shape served to the desktop (identity + content;
    /// internal bookkeeping like `dedupe_key` stays server-side).
    pub fn view(&self) -> serde_json::Value {
        serde_json::json!({
            "id": self.id,
            "bot_id": self.bot_id,
            "session_id": self.session_id,
            "kind": self.kind,
            "title": self.title,
            "detail": self.detail,
            "prompt": self.prompt,
            "created_at": self.created_at,
            "status": self.status,
        })
    }
}

/// One "a suggestion was surfaced here in this day-part" mark —
/// the rate limit's memory. A mark is written when a suggestion is
/// CREATED for a conversation (the pending card itself keeps the
/// slot filled while it waits; the mark is what still blocks a
/// replacement after the card is decided).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SurfacedMark {
    pub bot_id: String,
    pub session_id: String,
    pub day_part: String,
    pub at: i64,
}

/// Everything Initiative-lite persists.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InitiativeData {
    #[serde(default)]
    pub suggestions: Vec<Suggestion>,
    #[serde(default)]
    pub surfaced: Vec<SurfacedMark>,
}

pub fn store_path(home: &Path) -> PathBuf {
    home.join("initiative.json")
}

/// Load the store. A missing file is an empty store; a corrupt one
/// is also treated as empty (the store is advisory — losing it can
/// at worst re-offer one already-decided suggestion, never lose
/// user work).
pub fn load_data(home: &Path) -> InitiativeData {
    match std::fs::read_to_string(store_path(home)) {
        Ok(body) => serde_json::from_str(&body).unwrap_or_default(),
        Err(_) => InitiativeData::default(),
    }
}

/// Persist the store (temp file + rename, like the other
/// DIAS_HOME JSON stores).
pub fn save_data(home: &Path, data: &InitiativeData) -> std::io::Result<()> {
    let body = serde_json::to_string_pretty(data)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    let tmp = home.join("initiative.json.tmp");
    std::fs::write(&tmp, body)?;
    std::fs::rename(&tmp, store_path(home))
}

// ---------------------------------------------------------------------------
// Signals — pure projections of durable records
// ---------------------------------------------------------------------------

/// A candidate suggestion grown from one durable record, before
/// gating. `at` is the source event's time (signal recency picks
/// the winner when several are live).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Signal {
    pub kind: SuggestionKind,
    pub dedupe_key: String,
    pub title: String,
    pub detail: String,
    pub prompt: String,
    pub at: i64,
}

/// Whitespace-folded, char-boundary-truncated excerpt for cards.
fn excerpt(text: &str, max_chars: usize) -> String {
    let folded = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if folded.chars().count() <= max_chars {
        return folded;
    }
    let kept: String = folded.chars().take(max_chars).collect();
    format!("{}…", kept.trim_end())
}

/// Signals from this bot's background subagent jobs, for one
/// conversation. A job belongs to the conversation when its
/// recorded parent session IS this session; a job with no recorded
/// parent session attaches to whichever of the bot's conversations
/// asks first (its dedupe key then pins it there).
pub fn signals_from_subagent_jobs(
    jobs: &[SubagentJob],
    session_id: &str,
    now: i64,
) -> Vec<Signal> {
    let mut out = Vec::new();
    for job in jobs {
        if !job.status.is_terminal() {
            continue;
        }
        let at = job.finished_at.unwrap_or(job.updated_at);
        if now - at > SIGNAL_MAX_AGE_S || at > now {
            continue;
        }
        match &job.parent_session {
            Some(parent) if parent != session_id => continue,
            _ => {}
        }
        let digest = job.task_digest.clone();
        let signal = match job.status {
            JobStatus::Failed => {
                let why = job
                    .report_json()
                    .and_then(|r| {
                        r.get("summary")
                            .and_then(|s| s.as_str())
                            .map(str::to_string)
                    })
                    .or_else(|| job.error.clone())
                    .unwrap_or_default();
                let why = excerpt(&why, EXCERPT_CHARS);
                Signal {
                    kind: SuggestionKind::JobFailed,
                    dedupe_key: format!("job_failed:{}", job.id),
                    title: format!("Background job failed: {digest}"),
                    detail: why.clone(),
                    prompt: format!(
                        "The background subagent job \"{digest}\" (id {}) failed. \
                         Details: {why} Please investigate what went wrong and fix it if you can. \
                         If the task is still needed, redo it; if something blocks you, tell me \
                         plainly what it is.",
                        job.id
                    ),
                    at,
                }
            }
            JobStatus::Interrupted => Signal {
                kind: SuggestionKind::JobInterrupted,
                dedupe_key: format!("job_interrupted:{}", job.id),
                title: format!("Background job interrupted: {digest}"),
                detail: "The server restarted while it was running, so it produced no result."
                    .to_string(),
                prompt: format!(
                    "The background subagent job \"{digest}\" (id {}) was interrupted by a \
                     server restart before it finished, so it produced no result. Please \
                     re-run that task now and report the result.",
                    job.id
                ),
                at,
            },
            JobStatus::Done => {
                let report = job.report_json();
                let report_status = report
                    .as_ref()
                    .and_then(|r| r.get("status").and_then(|s| s.as_str()).map(str::to_string));
                match report_status.as_deref() {
                    Some("partial") | Some("unstructured") => {
                        let summary = report
                            .as_ref()
                            .and_then(|r| {
                                r.get("summary")
                                    .and_then(|s| s.as_str())
                                    .map(str::to_string)
                            })
                            .unwrap_or_default();
                        let summary = excerpt(&summary, EXCERPT_CHARS);
                        Signal {
                            kind: SuggestionKind::JobPartial,
                            dedupe_key: format!("job_partial:{}", job.id),
                            title: format!("Background job only partly done: {digest}"),
                            detail: summary.clone(),
                            prompt: format!(
                                "The background subagent job \"{digest}\" (id {}) finished only \
                                 PARTIALLY — its result was never confirmed. Its report said: \
                                 \"{summary}\" Please complete the remaining work (or verify \
                                 what it claimed), and clearly mark anything that is still \
                                 unverified.",
                                job.id
                            ),
                            at,
                        }
                    }
                    Some("failed") => {
                        let summary = report
                            .as_ref()
                            .and_then(|r| {
                                r.get("summary")
                                    .and_then(|s| s.as_str())
                                    .map(str::to_string)
                            })
                            .unwrap_or_default();
                        let summary = excerpt(&summary, EXCERPT_CHARS);
                        Signal {
                            kind: SuggestionKind::JobFailed,
                            dedupe_key: format!("job_failed:{}", job.id),
                            title: format!("Background job failed: {digest}"),
                            detail: summary.clone(),
                            prompt: format!(
                                "The background subagent job \"{digest}\" (id {}) failed. \
                                 Details: {summary} Please investigate what went wrong and fix \
                                 it if you can. If the task is still needed, redo it; if \
                                 something blocks you, tell me plainly what it is.",
                                job.id
                            ),
                            at,
                        }
                    }
                    _ => continue,
                }
            }
            JobStatus::Running => continue,
        };
        out.push(signal);
    }
    out
}

/// Signals from this bot's routines. Routines are bot-level, not
/// conversation-level, so their signals attach ONLY to the bot's
/// canonical DM session (`botmsg_<bot_id>`) — the main chat.
pub fn signals_from_cron_jobs(
    jobs: &[CronJob],
    bot_id: &str,
    session_id: &str,
    now: i64,
) -> Vec<Signal> {
    if session_id != format!("botmsg_{bot_id}") {
        return Vec::new();
    }
    let mut out = Vec::new();
    for job in jobs {
        let Some(last) = job.history.last() else { continue };
        let failing = last.status == CronOutcomeStatus::Error || job.disabled_reason.is_some();
        if !failing {
            continue;
        }
        let at = job.last_run_at.unwrap_or(last.at);
        if now - at > SIGNAL_MAX_AGE_S || at > now {
            continue;
        }
        let name = job
            .name
            .clone()
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| excerpt(&job.prompt, 60));
        let last_error = excerpt(last.error.as_deref().unwrap_or(""), EXCERPT_CHARS);
        let failures = job.consecutive_failures.max(1);
        // Q6-B: an auth-class failure cards as a RECONNECT signal
        // from the FIRST such run — the connectors already retried
        // once after a token refresh before reporting it, so the
        // first surfaced auth error is actionable; waiting for the
        // 5-failure auto-disable would burn four more runs that
        // cannot succeed. A generic failure keeps the existing
        // RoutineFailing card. One job yields exactly one of the
        // two, never both.
        let auth = last.error.as_deref().map_or(false, is_auth_failure);
        if auth {
            let mut detail = format!(
                "{failures} failed run(s) in a row because its connector lost its sign-in. \
                 Last error: {last_error} Reconnect the connector in Settings → Connectors, \
                 then re-enable the routine — it cannot succeed until you do."
            );
            if let Some(reason) = &job.disabled_reason {
                detail = format!("{detail} Auto-disabled: {}", excerpt(reason, 160));
            }
            let mut prompt = format!(
                "The routine \"{name}\" (id {}) keeps failing because its connector lost its \
                 sign-in. Last error: {last_error} Please tell me exactly which connector \
                 needs reconnecting and how to reconnect it (Settings → Connectors). ",
                job.id
            );
            if job.disabled_reason.is_some() {
                prompt.push_str(
                    "The routine auto-disabled itself after repeated failures, so it stays \
                     paused until I reconnect the connector and re-enable it. ",
                );
            }
            prompt.push_str(
                "Do not try to work around the sign-in — the routine cannot succeed until I \
                 reconnect it.",
            );
            out.push(Signal {
                kind: SuggestionKind::RoutineReconnect,
                dedupe_key: format!("routine_reconnect:{}:{at}", job.id),
                title: format!("Routine needs reconnect: {name}"),
                detail,
                prompt,
                at,
            });
            continue;
        }
        let mut detail = format!("{failures} failed run(s) in a row. Last error: {last_error}");
        if let Some(reason) = &job.disabled_reason {
            detail = format!("{detail} Auto-disabled: {}", excerpt(reason, 160));
        }
        out.push(Signal {
            kind: SuggestionKind::RoutineFailing,
            dedupe_key: format!("routine_failing:{}:{at}", job.id),
            title: format!("Routine failing: {name}"),
            detail,
            prompt: format!(
                "The routine \"{name}\" (id {}) has failed {failures} run(s) in a row. \
                 Last error: {last_error} Please investigate the cause and fix what you can. \
                 If you cannot fix it, explain what is blocking it.",
                job.id
            ),
            at,
        });
    }
    out
}

/// P5 — "plan left unfinished": the signal fires when a
/// conversation is (re)opened and its durable session plan still
/// has open steps. The plan's own `updated_at` is the event time
/// and part of the dedupe key: work the plan again (a new
/// `updated_at`) and a new card may surface; leave it untouched
/// and the decided event never resurfaces. Stale plans (older
/// than the shared max age) stay quiet.
pub fn signals_from_open_plan(
    plan: &crate::tools::plan::SessionPlan,
    session_id: &str,
    now: i64,
) -> Vec<Signal> {
    let open: Vec<&crate::tools::plan::PlanStep> = plan
        .steps
        .iter()
        .filter(|s| s.status == "pending" || s.status == "in_progress")
        .collect();
    if open.is_empty() || plan.steps.is_empty() {
        return Vec::new();
    }
    let at = plan.updated_at;
    if now - at > SIGNAL_MAX_AGE_S || at > now {
        return Vec::new();
    }
    let done = plan.steps.iter().filter(|s| s.status == "done").count();
    let open_list = open
        .iter()
        .map(|s| format!("- {}", excerpt(&s.text, 80)))
        .collect::<Vec<_>>()
        .join("\n");
    vec![Signal {
        kind: SuggestionKind::PlanUnfinished,
        dedupe_key: format!("plan_unfinished:{session_id}:{at}"),
        title: "Plan left unfinished".to_string(),
        detail: format!(
            "{done}/{} steps done — {} still open. Next: {}",
            plan.steps.len(),
            open.len(),
            excerpt(&open[0].text, EXCERPT_CHARS),
        ),
        prompt: format!(
            "Continue the unfinished plan in this conversation and finish its \
             remaining steps:\n{open_list}\nKeep the plan current with \
             update_plan as you work, and finish with a summary of what was \
             completed."
        ),
        at,
    }]
}

/// One Goal Runner pause episode, in the plain shape the signal
/// fn consumes (the runner's store type stays the runner's —
/// the Initiative route maps between the two).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunnerPauseFact {
    /// payment | budget | challenge | denied | no_progress
    pub reason: String,
    pub since: i64,
    pub goal_title: String,
}

/// P5 — "Goal Runner paused": the bot's continuation engine is
/// holding for the owner — a payment approval is parked, the
/// daily budget ran out, or a human check is waiting in the
/// bot's browser. A bot-level signal: it attaches only to
/// the bot's canonical DM conversation, like the routine-failure
/// signal. The episode's start is part of the dedupe key: the
/// same pause never re-cards after a decision; a NEW pause (a
/// later episode) may.
pub fn signals_from_goal_runner_pauses(
    facts: &[(String, RunnerPauseFact)],
    bot_id: &str,
    session_id: &str,
    now: i64,
) -> Vec<Signal> {
    if session_id != format!("botmsg_{bot_id}") {
        return Vec::new();
    }
    let mut out = Vec::new();
    for (fact_bot, fact) in facts {
        if fact_bot != bot_id {
            continue;
        }
        if now - fact.since > SIGNAL_MAX_AGE_S || fact.since > now {
            continue;
        }
        let (title, detail, prompt) = if fact.reason == "payment" {
            (
                "Goal Runner paused — payment waiting".to_string(),
                format!(
                    "While pursuing \"{}\", the Goal Runner hit a payment that \
                     needs your approval. The engine stays paused until you \
                     allow or deny it — it never proceeds past a payment on \
                     its own.",
                    excerpt(&fact.goal_title, 80),
                ),
                format!(
                    "The Goal Runner paused on my goal \"{}\" because a payment \
                     approval is waiting. Tell me exactly what payment is \
                     waiting, what it is for, and what happens after I decide \
                     it in the Activity panel.",
                    fact.goal_title
                ),
            )
        } else if fact.reason == "denied" {
            (
                "Goal Runner paused — payment denied".to_string(),
                format!(
                    "While pursuing \"{}\", the Goal Runner tried a payment you \
                     denied. The engine stays paused for that goal until you \
                     clear the denied payment in this bot's Goal panel — it \
                     never retries a payment you have denied.",
                    excerpt(&fact.goal_title, 80),
                ),
                format!(
                    "The Goal Runner paused on my goal \"{}\" because a payment \
                     I denied is recorded against it. Tell me exactly which \
                     payment was denied, and what I need to do in the Goal \
                     panel if I want the engine to try again.",
                    fact.goal_title
                ),
            )
        } else if fact.reason == "no_progress" {
            (
                "Goal Runner paused — no progress".to_string(),
                format!(
                    "The Goal Runner ran twice in a row on \"{}\" without \
                     completing a step, so it paused instead of burning more \
                     turns. It resumes when you clear the block in this bot's \
                     Goal panel, resume the goal, or the goal changes.",
                    excerpt(&fact.goal_title, 80),
                ),
                format!(
                    "The Goal Runner paused on my goal \"{}\" because its last \
                     runs made no progress. Summarize what the runs did, what \
                     seems stuck, and what you would change before I clear \
                     the block.",
                    fact.goal_title
                ),
            )
        } else if fact.reason == "challenge" {
            (
                "Goal Runner paused — human check waiting".to_string(),
                format!(
                    "While pursuing \"{}\", the bot hit a human check (CAPTCHA) \
                     in its browser and flagged you for help. The engine stays \
                     paused until you clear the check in the bot's live browser \
                     view and release control — it never solves or works around \
                     a human check.",
                    excerpt(&fact.goal_title, 80),
                ),
                format!(
                    "The Goal Runner paused on my goal \"{}\" because a human \
                     check (CAPTCHA) is waiting for me in the bot's browser. \
                     Tell me which site is challenging the bot and exactly what \
                     I need to do in the live browser view to unblock it.",
                    fact.goal_title
                ),
            )
        } else {
            (
                "Goal Runner paused — daily budget reached".to_string(),
                format!(
                    "The Goal Runner used up its daily budget while pursuing \
                     \"{}\". It resumes tomorrow, or sooner if you raise the \
                     budget in this bot's Goal panel.",
                    excerpt(&fact.goal_title, 80),
                ),
                format!(
                    "The Goal Runner hit its daily budget while pursuing my \
                     goal \"{}\". Summarize what is done and what remains, \
                     and what budget change you would recommend.",
                    fact.goal_title
                ),
            )
        };
        out.push(Signal {
            kind: SuggestionKind::GoalRunnerPaused,
            dedupe_key: format!(
                "goal_runner_paused:{bot_id}:{}:{}",
                fact.reason, fact.since
            ),
            title,
            detail,
            prompt,
            at: fact.since,
        });
    }
    out
}

/// One long run that ended blocked on a human check, in the
/// plain shape the signal fn consumes (the long-run journal
/// stays the long_runs module's — the Initiative route maps
/// between the two).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LongRunChallengeFact {
    pub run_id: String,
    pub task: String,
    pub ended_at: i64,
}

/// "Long run blocked on a human check": a work-until-done run
/// stopped on a CAPTCHA the owner has not cleared, so its task
/// is unfinished and the unblocking step is the owner's (clear
/// the check in the bot's live browser view). A bot-level
/// signal, canonical DM conversation only, like the runner
/// pause. The run id is the dedupe key: one card per blocked
/// run, never a re-card after a decision.
pub fn signals_from_long_run_challenge_blocks(
    facts: &[(String, LongRunChallengeFact)],
    bot_id: &str,
    session_id: &str,
    now: i64,
) -> Vec<Signal> {
    if session_id != format!("botmsg_{bot_id}") {
        return Vec::new();
    }
    let mut out = Vec::new();
    for (fact_bot, fact) in facts {
        if fact_bot != bot_id {
            continue;
        }
        if now - fact.ended_at > SIGNAL_MAX_AGE_S || fact.ended_at > now {
            continue;
        }
        out.push(Signal {
            kind: SuggestionKind::RunBlockedOnChallenge,
            dedupe_key: format!("long_run_challenge_blocked:{bot_id}:{}", fact.run_id),
            title: "Long run blocked — human check waiting".to_string(),
            detail: format!(
                "The work-until-done run \"{}\" stopped on a human check \
                 (CAPTCHA) in the bot's browser and the task is unfinished. \
                 The bot stays flagged in its live browser view — clearing \
                 the check there unblocks the work.",
                excerpt(&fact.task, 80),
            ),
            prompt: format!(
                "My work-until-done run \"{}\" stopped because a human check \
                 (CAPTCHA) is waiting for me in the bot's browser. Tell me \
                 which site is challenging the bot, what is left of the \
                 task, and exactly what I need to do in the live browser \
                 view to unblock it.",
                fact.task
            ),
            at: fact.ended_at,
        });
    }
    out
}

/// One DM the primary bot sent, in the plain shape the signal
/// fns consume (the `BotDM` store type stays the groups module's
/// — the Initiative route maps between the two). `status` is the
/// DM lifecycle string (`pending` / `replied` / `timeout` /
/// `failed`); `created_at` is the only timestamp a DM row
/// carries, so it is the event time for both signals below.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrimaryDmFact {
    pub dm_id: String,
    pub to_bot_id: String,
    pub to_bot_name: String,
    pub task: String,
    pub status: String,
    pub created_at: i64,
}

/// How many timeouts to the same teammate inside the shared
/// 7-day window make the "teammate not answering" episode
/// (Primary Bot design §3.6 tier A.2).
pub const PRIMARY_DM_TIMEOUT_EPISODE_MIN: usize = 2;

/// Primary Bot P3 — "a delegated DM finished": one signal per
/// terminal DM the primary sent, so the owner can be offered a
/// synthesized report while the result is still fresh in the
/// primary's DM-results context. A bot-level signal: it attaches
/// only to the primary's canonical DM conversation, and the
/// route only gathers facts for the currently designated
/// primary — the DM id is the dedupe key, so one DM can produce
/// at most one card in its life (design §10.1-Q15). Whether the
/// primary has actually synthesized anything is NOT knowable
/// without reading transcripts, so it is never part of the
/// signal (the Initiative doctrine).
pub fn signals_from_primary_dm_done(
    facts: &[(String, PrimaryDmFact)],
    bot_id: &str,
    session_id: &str,
    now: i64,
) -> Vec<Signal> {
    if session_id != format!("botmsg_{bot_id}") {
        return Vec::new();
    }
    let mut out = Vec::new();
    for (fact_bot, fact) in facts {
        if fact_bot != bot_id {
            continue;
        }
        if now - fact.created_at > SIGNAL_MAX_AGE_S || fact.created_at > now {
            continue;
        }
        let outcome = match fact.status.as_str() {
            "replied" => "got a reply — its result is already in your context \
                          with your recent DM results",
            "timeout" => "timed out with no reply",
            "failed" => "failed before a reply came back",
            _ => continue,
        };
        let task = excerpt(&fact.task, 80);
        out.push(Signal {
            kind: SuggestionKind::PrimaryDmDone,
            dedupe_key: format!("primary_dm_done:{}", fact.dm_id),
            title: format!("Delegated work finished: {}", fact.to_bot_name),
            detail: format!(
                "The DM you sent {} (\"{task}\") {outcome}.",
                fact.to_bot_name
            ),
            prompt: format!(
                "A task I delegated to {} by DM (\"{task}\") has finished \
                 with status: {}. The outcome was delivered into your \
                 context with your recent DM results. Please give me a \
                 short synthesized report: what was asked, what came back \
                 (or that nothing did), and anything still open. Do not \
                 start new work or re-delegate unless I ask.",
                fact.to_bot_name, fact.status
            ),
            at: fact.created_at,
        });
    }
    out
}

/// Primary Bot P3 — "a teammate keeps timing out": the same
/// recipient reaching [`PRIMARY_DM_TIMEOUT_EPISODE_MIN`] timeouts
/// inside the 7-day window is one episode and yields ONE signal,
/// keyed by the newest timeout of the latest pair (design
/// §10.1-Q17): once that card is decided, only a LATER timeout —
/// a new episode's second strike — can card again. Canonical DM
/// conversation only, like every bot-level signal.
pub fn signals_from_primary_dm_timeouts(
    facts: &[(String, PrimaryDmFact)],
    bot_id: &str,
    session_id: &str,
    now: i64,
) -> Vec<Signal> {
    if session_id != format!("botmsg_{bot_id}") {
        return Vec::new();
    }
    // This primary's in-window timeouts, grouped by recipient.
    let mut by_teammate: std::collections::BTreeMap<&str, Vec<&PrimaryDmFact>> =
        std::collections::BTreeMap::new();
    for (fact_bot, fact) in facts {
        if fact_bot != bot_id || fact.status != "timeout" {
            continue;
        }
        if now - fact.created_at > SIGNAL_MAX_AGE_S || fact.created_at > now {
            continue;
        }
        by_teammate
            .entry(fact.to_bot_id.as_str())
            .or_default()
            .push(fact);
    }
    let mut out = Vec::new();
    for strikes in by_teammate.into_values() {
        if strikes.len() < PRIMARY_DM_TIMEOUT_EPISODE_MIN {
            continue;
        }
        let mut strikes = strikes;
        strikes.sort_by_key(|f| f.created_at);
        // The episode's card is keyed by the second strike of the
        // latest pair — the newest timeout in the window.
        let newest = strikes[strikes.len() - 1];
        let count = strikes.len();
        let task = excerpt(&newest.task, 80);
        out.push(Signal {
            kind: SuggestionKind::PrimaryDmTimeouts,
            dedupe_key: format!(
                "primary_dm_timeouts:{}:{}",
                newest.to_bot_id, newest.dm_id
            ),
            title: format!("Teammate not answering: {}", newest.to_bot_name),
            detail: format!(
                "{} has timed out {count} times in the last 7 days when you \
                 handed it work by DM (most recently on \"{task}\"). It may \
                 be stuck, misconfigured, or working on something that \
                 never finishes.",
                newest.to_bot_name
            ),
            prompt: format!(
                "{} has timed out {count} times in the last 7 days when I \
                 delegated work to it by DM. Please check what you know \
                 about its state from your delegation record and recent DM \
                 results, and tell me plainly: what it was asked, what \
                 might be wrong, and what you recommend I do (check its \
                 panel, reassign its work, or leave it). Do not re-delegate \
                 the same work to it until I decide.",
                newest.to_bot_name
            ),
            at: newest.created_at,
        });
    }
    out
}

// ---------------------------------------------------------------------------
// The planner — pure gating over the store
// ---------------------------------------------------------------------------

/// What evaluating one conversation yields.
pub enum Plan {
    /// A pending card already exists — serve it, change nothing.
    Existing(Suggestion),
    /// A new card was planned — the caller persists the returned
    /// suggestion AND its surfaced mark together.
    Create(Suggestion, SurfacedMark),
    /// Nothing to surface (no live signal, or the day-part's slot
    /// is already used).
    None,
}

/// Evaluate one conversation against the store. Pure: all state
/// changes are returned for the caller to persist atomically.
pub fn plan(
    data: &InitiativeData,
    bot_id: &str,
    session_id: &str,
    signals: &[Signal],
    now: i64,
) -> Plan {
    // A pending card is this conversation's one suggestion until
    // the owner decides it — regardless of day-part boundaries.
    if let Some(pending) = data
        .suggestions
        .iter()
        .find(|s| {
            s.bot_id == bot_id && s.session_id == session_id && s.status == SuggestionStatus::Pending
        })
        .cloned()
    {
        return Plan::Existing(pending);
    }
    // Rate limit: one surfacing per conversation per day-part.
    let day_part = day_part_key(now);
    if data.surfaced.iter().any(|m| {
        m.bot_id == bot_id && m.session_id == session_id && m.day_part == day_part
    }) {
        return Plan::None;
    }
    // Dismiss/accept memory: a source event that already produced
    // a card (in ANY state) never produces another.
    let mut candidates: Vec<&Signal> = signals
        .iter()
        .filter(|sig| {
            !data
                .suggestions
                .iter()
                .any(|s| s.bot_id == bot_id && s.dedupe_key == sig.dedupe_key)
        })
        .collect();
    // Newest source event wins.
    candidates.sort_by_key(|sig| std::cmp::Reverse(sig.at));
    let Some(signal) = candidates.into_iter().next() else {
        return Plan::None;
    };
    let suggestion = Suggestion {
        id: format!("init_{}", uuid::Uuid::new_v4().simple()),
        bot_id: bot_id.to_string(),
        session_id: session_id.to_string(),
        kind: signal.kind,
        dedupe_key: signal.dedupe_key.clone(),
        title: signal.title.clone(),
        detail: signal.detail.clone(),
        prompt: signal.prompt.clone(),
        created_at: now,
        status: SuggestionStatus::Pending,
        decided_at: None,
    };
    let mark = SurfacedMark {
        bot_id: bot_id.to_string(),
        session_id: session_id.to_string(),
        day_part,
        at: now,
    };
    Plan::Create(suggestion, mark)
}

/// Record an owner's decision on a suggestion. Returns the updated
/// suggestion, or `None` when no such pending suggestion exists
/// for this bot (unknown id, another bot's card, already decided).
pub fn decide(
    data: &mut InitiativeData,
    bot_id: &str,
    suggestion_id: &str,
    accept: bool,
    now: i64,
) -> Option<Suggestion> {
    let suggestion = data
        .suggestions
        .iter_mut()
        .find(|s| s.id == suggestion_id && s.bot_id == bot_id)?;
    if suggestion.status != SuggestionStatus::Pending {
        return None;
    }
    suggestion.status = if accept {
        SuggestionStatus::Accepted
    } else {
        SuggestionStatus::Dismissed
    };
    suggestion.decided_at = Some(now);
    Some(suggestion.clone())
}

#[cfg(test)]
#[path = "initiative_tests.rs"]
mod initiative_tests;
