//! Cron scheduler: fires due bot jobs from `$BOOM_HOME/crons.json`.
//!
//! Started ONLY from the real serve paths ([`super::serve_on_port`]
//! and [`super::spawn_server`]) — never from `AppState` construction,
//! so tests that build states/routers never fire jobs.
//!
//! Every 30 s the loop claims the jobs due at that moment
//! ([`crate::tools::cron::take_due_jobs_at`]): claiming marks
//! `last_run_at` and recomputes `next_run_at` from *now* in the same
//! persisted write, so a long or failed turn can never re-fire on
//! the next tick and missed runs collapse into a single run. Each
//! claimed job then runs ONE real bot turn through the same dispatch
//! as `POST /api/bots/{id}/message`
//! ([`super::routes::bots::run_bot_message_turn`]), on the job's own
//! session `cron_<job_id>`. A failing turn is logged via `api_log`
//! and never kills the loop.
//!
//! Every run also records a [`cron_tools::CronOutcome`] on the job
//! (status, duration, reply excerpt / error, delivery result) via
//! [`cron_tools::record_outcome_at`], which maintains the
//! consecutive-failure auto-disable guardrail. When the job carries
//! `deliver_to`, a successful run's reply is additionally sent to
//! that channel chat through the channel runner's send path
//! ([`super::channel_runner::send_reply`]); a delivery failure is
//! recorded in the outcome and logged, never treated as a crash.

use std::time::{Duration, Instant};

use super::channel_runner;
use super::routes::bots::{run_bot_message_turn, BotTurnError};
use super::state::{now_epoch, AppState};
use crate::tools::cron::{self as cron_tools, CronJob, CronOutcome, CronOutcomeStatus};

const TICK_INTERVAL: Duration = Duration::from_secs(30);

/// Spawn the scheduler loop on the current tokio runtime.
pub fn start_scheduler(state: AppState) {
    tokio::spawn(async move {
        state.api_log("cron scheduler started (30s tick)");
        loop {
            tick(&state).await;
            tokio::time::sleep(TICK_INTERVAL).await;
        }
    });
}

/// One scheduler pass: claim due jobs, then fire each in its own task
/// (a slow turn for one bot must not delay another bot's job; the
/// per-bot turn lock inside the dispatch still serializes turns OF
/// THE SAME bot, refusing with `Busy`, which is logged and skipped).
async fn tick(state: &AppState) {
    let path = cron_tools::crons_path();
    let due = match cron_tools::take_due_jobs_at(&path, now_epoch()) {
        Ok(due) => due,
        Err(e) => {
            state.api_log(format!("cron scheduler: claiming due jobs failed: {e}"));
            return;
        }
    };
    for job in due {
        let state = state.clone();
        tokio::spawn(async move {
            fire(&state, &job).await;
        });
    }
}

/// Run one claimed (scheduled) job: the shared fire path with the
/// job's own prompt and `trigger_source = "schedule"`.
async fn fire(state: &AppState, job: &CronJob) {
    fire_with(state, job, job.prompt.clone(), "schedule".to_string()).await;
}

/// Fire one EVENT-triggered job (channel message / webhook) through
/// the exact same path as a scheduled fire — same turn runner, same
/// `cron_<job_id>` session, same outcome recording (with
/// `trigger_source` set), same `deliver_to` delivery and the same
/// consecutive-failure auto-disable. Called by
/// `super::routine_triggers` after its rate-limit check.
pub(crate) async fn fire_event(
    state: &AppState,
    job: &CronJob,
    prompt: String,
    trigger_source: String,
) {
    fire_with(state, job, prompt, trigger_source).await;
}

/// The one fire implementation: run `prompt` as a bot turn, log the
/// outcome, record it on the job, and deliver the reply when the job
/// has a `deliver_to`.
async fn fire_with(state: &AppState, job: &CronJob, prompt: String, trigger_source: String) {
    let started = Instant::now();
    let bot = match state.storage.get_bot(&job.bot_id) {
        Some(bot) => bot,
        None => {
            let msg = format!("bot '{}' no longer exists", job.bot_id);
            state.api_log(format!(
                "cron {}: {msg} — run recorded as failed (job stays scheduled \
                 until the failure guardrail disables it)",
                job.id
            ));
            record(
                state,
                job,
                CronOutcomeStatus::Error,
                started,
                None,
                Some(msg),
                None,
                &trigger_source,
            );
            return;
        }
    };
    let session_id = format!("cron_{}", job.id);
    match run_bot_message_turn(state, &bot, &prompt, "scheduler", &session_id, None, Vec::new()).await {
        Ok(reply) => {
            state.api_log(format!(
                "cron {}: ran job for bot '{}'",
                job.id, job.bot_id
            ));
            let delivery = deliver(state, job, &reply).await;
            record(
                state,
                job,
                CronOutcomeStatus::Ok,
                started,
                Some(cron_tools::reply_excerpt(&reply)),
                None,
                delivery,
                &trigger_source,
            );
        }
        Err(BotTurnError::NotConfigured) => {
            state.api_log(format!(
                "cron {}: skipped — no LLM provider configured",
                job.id
            ));
            record(
                state,
                job,
                CronOutcomeStatus::Skipped,
                started,
                None,
                Some("no LLM provider configured".to_string()),
                None,
                &trigger_source,
            );
        }
        Err(BotTurnError::Busy) => {
            state.api_log(format!(
                "cron {}: skipped — bot '{}' is mid-turn",
                job.id, job.bot_id
            ));
            record(
                state,
                job,
                CronOutcomeStatus::Busy,
                started,
                None,
                Some(format!("bot '{}' is mid-turn", job.bot_id)),
                None,
                &trigger_source,
            );
        }
        Err(BotTurnError::Failed(msg)) => {
            state.api_log(format!("cron {}: turn failed: {msg}", job.id));
            record(
                state,
                job,
                CronOutcomeStatus::Error,
                started,
                None,
                Some(msg),
                None,
                &trigger_source,
            );
        }
    }
}

/// Persist one run's outcome on the job. Recording is bookkeeping,
/// not part of the run: a failure here is logged, never propagated.
/// When the record trips the auto-disable guardrail, that is logged
/// too so the disable is visible in the api log, not only in
/// `cron_list`.
#[allow(clippy::too_many_arguments)]
fn record(
    state: &AppState,
    job: &CronJob,
    status: CronOutcomeStatus,
    started: Instant,
    reply_excerpt: Option<String>,
    error: Option<String>,
    delivery: Option<String>,
    trigger_source: &str,
) {
    let outcome = CronOutcome {
        at: now_epoch(),
        status,
        duration_ms: started.elapsed().as_millis() as u64,
        reply_excerpt,
        error,
        delivery,
        trigger_source: Some(trigger_source.to_string()),
    };
    let path = cron_tools::crons_path();
    match cron_tools::record_outcome_at(&path, &job.id, outcome) {
        Ok(Some(updated)) => {
            if !updated.enabled {
                if let Some(reason) = &updated.disabled_reason {
                    state.api_log(format!("cron {}: {reason}", job.id));
                }
            }
        }
        Ok(None) => {
            state.api_log(format!(
                "cron {}: job was removed mid-run — outcome not recorded",
                job.id
            ));
        }
        Err(e) => {
            state.api_log(format!(
                "cron {}: recording run outcome failed: {e}",
                job.id
            ));
        }
    }
}

/// Deliver a successful run's reply to the job's `deliver_to`
/// target through the channel runner's send path. Returns the
/// outcome's `delivery` field: `None` when the job has no target,
/// otherwise `"sent"`, `"failed: …"` or `"skipped: …"`. An
/// unresolvable target (malformed value, unconfigured channel) is
/// a recorded delivery failure — never an error of the run itself.
async fn deliver(state: &AppState, job: &CronJob, reply: &str) -> Option<String> {
    let target = job.deliver_to.as_deref()?;
    let Some((channel, chat_id)) = cron_tools::parse_deliver_target(target) else {
        return Some(format!("failed: malformed deliver_to '{target}'"));
    };
    if reply.trim().is_empty() {
        return Some("skipped: reply was empty".to_string());
    }
    match channel_runner::send_reply(state, channel, chat_id, reply).await {
        Ok(_) => {
            state.api_log(format!(
                "cron {}: delivered reply to {target}",
                job.id
            ));
            Some("sent".to_string())
        }
        Err(e) => {
            state.api_log(format!(
                "cron {}: delivery to {target} failed: {e}",
                job.id
            ));
            Some(format!("failed: {e}"))
        }
    }
}
