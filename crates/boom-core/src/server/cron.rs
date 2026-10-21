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

use std::time::Duration;

use super::routes::bots::{run_bot_message_turn, BotTurnError};
use super::state::{now_epoch, AppState};
use crate::tools::cron::{self as cron_tools, CronJob};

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

/// Run one claimed job as a bot turn and log the outcome.
async fn fire(state: &AppState, job: &CronJob) {
    let bot = match state.storage.get_bot(&job.bot_id) {
        Some(bot) => bot,
        None => {
            state.api_log(format!(
                "cron {}: bot '{}' no longer exists — run skipped (job stays scheduled)",
                job.id, job.bot_id
            ));
            return;
        }
    };
    let session_id = format!("cron_{}", job.id);
    match run_bot_message_turn(state, &bot, &job.prompt, "scheduler", &session_id, None, Vec::new()).await {
        Ok(_) => {
            state.api_log(format!(
                "cron {}: ran job for bot '{}'",
                job.id, job.bot_id
            ));
        }
        Err(BotTurnError::NotConfigured) => {
            state.api_log(format!(
                "cron {}: skipped — no LLM provider configured",
                job.id
            ));
        }
        Err(BotTurnError::Busy) => {
            state.api_log(format!(
                "cron {}: skipped — bot '{}' is mid-turn",
                job.id, job.bot_id
            ));
        }
        Err(BotTurnError::Failed(msg)) => {
            state.api_log(format!("cron {}: turn failed: {msg}", job.id));
        }
    }
}
