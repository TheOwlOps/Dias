//! Cron scheduler: fires due bot jobs from `$DIAS_HOME/crons.json`.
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
//! IDEA 1: every fire is driven by a durable ticket
//! (`server::tickets`): intaked at `fire_with` entry with a
//! deterministic id (schedule slot / triggering message / webhook
//! delivery key), claimed, and only resolved — outcome recorded
//! ONCE, on the ticket's terminal resolution — when the turn (and
//! any delivery effect) settles. `Busy`/turn failures retry via
//! the ticket pump with bounded backoff instead of being dropped.
//
//! Every run also records a [`cron_tools::CronOutcome`] on the job
//! (status, duration, reply excerpt / error, delivery result) via
//! [`cron_tools::record_outcome_at`], which maintains the
//! consecutive-failure auto-disable guardrail. When the job carries
//! `deliver_to`, a successful run's reply is additionally sent to
//! that channel chat through the channel runner's ticketed
//! delivery helper (`deliver_ticket_reply` — the same
//! persist→attempted→send→confirm discipline as channel replies,
//! F1); a delivery failure is
//! recorded in the outcome and logged, never treated as a crash.

use std::time::{Duration, Instant};

use super::channel_runner;
use super::routes::bots::{run_bot_message_turn_full, BotTurnError};
use super::state::{now_epoch, AppState};
use super::tickets::{
    cap_reply, DeliveryStatus, NewTicket, Ticket, TicketState,
};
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
    // Email-triggered routines poll on the same tick (spawned: the
    // mailbox round-trips must not delay schedule claims; the poll
    // itself refuses to overlap a still-running previous poll).
    let email_state = state.clone();
    tokio::spawn(async move {
        super::routine_triggers::poll_email_triggers(&email_state).await;
    });
    // Web-change routines poll on the same tick too (spawned: page
    // fetches must not delay schedule claims; the poll itself
    // refuses to overlap a still-running previous poll).
    let web_state = state.clone();
    tokio::spawn(async move {
        super::routine_triggers::poll_web_change_triggers(&web_state).await;
    });
    // Location routines poll on the same tick too (spawned: a
    // position probe must not delay schedule claims; the poll
    // itself throttles to 60 s and refuses to overlap).
    let location_state = state.clone();
    tokio::spawn(async move {
        super::routine_triggers::poll_location_triggers(&location_state).await;
    });
    // Goal Runner (P1): per-bot goal continuation polls on the
    // same tick (spawned; the poll refuses to overlap itself, and
    // continuation turns run detached under the per-bot turn lock).
    let runner_state = state.clone();
    tokio::spawn(async move {
        super::goal_runner::poll_goal_runner(&runner_state).await;
    });
    // Deal Watcher: due price watches are re-checked on the same
    // tick (spawned; the poll refuses to overlap itself, and each
    // watch's own check interval — not the tick — sets its pace).
    let price_state = state.clone();
    tokio::spawn(async move {
        super::price_watcher::poll_price_watches(&price_state).await;
    });
    // Proactive Messages: due deferred deliveries + new durable
    // signals are appended to bots' DMs on the same tick (spawned;
    // the poll refuses to overlap itself, and delivery is a ledger
    // write + session append, never a turn).
    let proactive_state = state.clone();
    tokio::spawn(async move {
        super::proactive::poll_proactive(&proactive_state).await;
    });
    // Meeting follow-ups: meetings that ended with notes get one
    // summary turn on their own session (spawned; the poll claims
    // each pending follow-up atomically and refuses to overlap).
    let meeting_state = state.clone();
    tokio::spawn(async move {
        super::meeting_followup::poll_meeting_followups(&meeting_state).await;
    });
}

/// Run one claimed (scheduled) job: the shared fire path with the
/// job's own prompt and `trigger_source = "schedule"`. The ticket
/// id keys on the claimed slot — the `last_run_at` the scheduler's
/// durable claim just wrote (threaded in via the claimed job).
async fn fire(state: &AppState, job: &CronJob) {
    let slot = job.last_run_at.unwrap_or_else(now_epoch);
    let ticket = NewTicket::routine_schedule(&job.bot_id, &job.id, slot, job.prompt.clone());
    fire_with(state, job, job.prompt.clone(), "schedule".to_string(), ticket).await;
}

/// Fire one EVENT-triggered job (channel message / webhook) through
/// the exact same path as a scheduled fire — same turn runner, same
/// `cron_<job_id>` session, same outcome recording (with
/// `trigger_source` set), same `deliver_to` delivery and the same
/// consecutive-failure auto-disable. Called by
/// `super::routine_triggers` after its rate-limit check, with the
/// deterministic ticket for the triggering event. Also the entry
/// for owner TEST-RUNS (`trigger_source = "test"`, a
/// `RoutineTest` ticket keyed per click): a test-run is
/// just a fire whose ticket says so; nothing in this path writes
/// `last_run_at` / `next_run_at`, so a test-run claims no schedule
/// slot — and its recorded outcome is exempt from the failure
/// streak (see `cron_tools::record_outcome_at`).
pub(crate) async fn fire_event(
    state: &AppState,
    job: &CronJob,
    prompt: String,
    trigger_source: String,
    ticket: NewTicket,
) {
    fire_with(state, job, prompt, trigger_source, ticket).await;
}

/// The one fire entry: intake the ticket (atomic create-if-absent),
/// claim it, and run the shared execution segment. A duplicate
/// intake (same deterministic id in any non-pending state) is
/// accept-once: no second execution, no second outcome.
async fn fire_with(
    state: &AppState,
    job: &CronJob,
    prompt: String,
    trigger_source: String,
    new_ticket: NewTicket,
) {
    let _ = (prompt, trigger_source); // the ticket carries both, verbatim
    let intake = state.tickets.intake(new_ticket);
    let ticket = intake.ticket;
    if !intake.created && ticket.state != TicketState::Pending {
        state.api_log(format!(
            "cron {}: duplicate fire suppressed by ticket {}",
            job.id, ticket.id
        ));
        return;
    }
    if state.tickets.claim_one(&ticket.id, now_epoch()).is_none() {
        return; // the pump claimed it first — it owns the execution
    }
    let _ = state.tickets.transition(
        &ticket.id,
        &[TicketState::Claimed],
        TicketState::Running,
        "fire",
    );
    let ticket = state.tickets.get(&ticket.id).unwrap_or(ticket);
    execute_ticket(state, job, &ticket).await;
}

/// The shared turn+deliver segment for one claimed routine ticket:
/// the live fire path and the ticket pump both land here (the pump
/// without re-running the scheduler claim or the trigger guards —
/// the fire was already accepted). The `CronOutcome` is recorded
/// ONCE, at the ticket's terminal resolution; intermediate Busy /
/// failure attempts live on the ticket only.
pub(crate) async fn execute_ticket(state: &AppState, job: &CronJob, ticket: &Ticket) {
    // N1: register this execution as live for the WHOLE segment
    // — the turn AND the delivery below (which runs after
    // `run_bot_message_turn` returns, i.e. after the per-bot turn
    // lock has been released). Zombie recovery never touches a
    // registered ticket, so a routine turn that legitimately
    // runs past the staleness bound unparked can no longer be
    // flipped, re-driven into a Busy burn, or raced by the pump.
    // The guard drops when this segment ends — completion,
    // panic or abort — and only then can the ticket go stale
    // and be recovered as genuinely dead.
    let _live_execution = super::tickets::register_live_execution(&ticket.id);
    let started = Instant::now();
    let started_epoch = now_epoch();
    let trigger_source = ticket
        .trigger_source
        .clone()
        .unwrap_or_else(|| "schedule".to_string());
    let prompt = ticket.prompt.clone().unwrap_or_else(|| job.prompt.clone());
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
                Some(msg.clone()),
                None,
                &trigger_source,
                Some(&ticket.id),
            );
            let _ = state.tickets.update(&ticket.id, |t| {
                t.state = TicketState::NeedsHuman;
                t.blocked_reason = Some("bot_missing".to_string());
                t.last_error = Some(msg);
                t.next_attempt_at = None;
            });
            return;
        }
    };
    let session_id = format!("cron_{}", job.id);
    // F8: a re-driven fire (pump retry of an interrupted attempt)
    // carries the recovery note — the earlier attempt may already
    // have performed external actions. First fires are untouched.
    let prompt = if super::tickets::is_redrive(ticket) {
        format!("{}\n\n{prompt}", super::tickets::RECOVERY_NOTE)
    } else {
        prompt
    };
    match run_bot_message_turn_full(state, &bot, &prompt, "scheduler", &session_id, None, Vec::new()).await {
        Ok(outcome) => {
            // Watchdog cut (BITE 1): the turn was cut mid-work by
            // the harness watchdog — the execution HAS ended (this
            // segment's live-execution registration drops on
            // return), so the ticket resolves HERE, by the watchdog
            // path: needs_human with the cut reason, outcome
            // recorded once as an error. It is never left `running`
            // for zombie recovery to re-drive, and the cut notice
            // is not delivered as if it were the routine's result.
            if let Some(cut) = &outcome.watchdog_cut {
                let reason = format!("turn cut by watchdog: {cut}");
                state.api_log(format!("cron {}: {reason}", job.id));
                record(
                    state,
                    job,
                    CronOutcomeStatus::Error,
                    started,
                    Some(cron_tools::reply_excerpt(&outcome.reply)),
                    Some(reason.clone()),
                    None,
                    &trigger_source,
                    Some(&ticket.id),
                );
                let _ = state.tickets.update(&ticket.id, |t| {
                    t.state = TicketState::NeedsHuman;
                    t.blocked_reason = Some("watchdog_cut".to_string());
                    t.last_error = Some(reason);
                    t.next_attempt_at = None;
                });
                return;
            }
            // Unsuccessful turn (bug hunt 2026-11-05, Bug B): the
            // harness flagged the turn unsuccessful (truthful
            // abort — early_exit / budget / max_turns without an
            // answer) or it was cancelled, but the reply text reads
            // like an answer. Recording Ok/done here was a fake
            // success: the job history claimed a completion the
            // harness itself disowned (the digest has always said
            // `success: false` for these). Resolve exactly like
            // the watchdog path above: outcome recorded once as an
            // error, ticket to needs_human, no delivery of the
            // abort text as if it were the routine's result.
            if let Some(failure) = &outcome.failure {
                let reason = format!("turn ended without completing ({failure})");
                state.api_log(format!("cron {}: {reason}", job.id));
                record(
                    state,
                    job,
                    CronOutcomeStatus::Error,
                    started,
                    Some(cron_tools::reply_excerpt(&outcome.reply)),
                    Some(reason.clone()),
                    None,
                    &trigger_source,
                    Some(&ticket.id),
                );
                let _ = state.tickets.update(&ticket.id, |t| {
                    t.state = TicketState::NeedsHuman;
                    t.blocked_reason = Some("turn_unsuccessful".to_string());
                    t.last_error = Some(reason);
                    t.next_attempt_at = None;
                });
                return;
            }
            // The no-tool-call FACT (Bug B, recording only): the
            // turn's own digest — written by the wiring layer
            // during the turn, joined to this ticket — shows
            // whether the model attempted any tool work at all.
            // A completion with zero tool calls is stamped on the
            // ticket as evidence; it does NOT change the outcome
            // (pure-text routines legitimately call no tools).
            // Best-effort: a missing/stale digest stamps nothing.
            let no_tool_calls = super::digests::last_turn_digest(&session_id)
                .filter(|d| {
                    d.ticket_id.as_deref() == Some(ticket.id.as_str())
                        || d.ts >= started_epoch - 2
                })
                .map(|d| d.tools_used.is_empty())
                .unwrap_or(false);
            let reply = outcome.reply;
            state.api_log(format!(
                "cron {}: ran job for bot '{}'",
                job.id, job.bot_id
            ));
            // No delivery target: the run is complete — record
            // the outcome (once) and finish the ticket.
            let Some(target) = job.deliver_to.clone() else {
                record(
                    state,
                    job,
                    CronOutcomeStatus::Ok,
                    started,
                    Some(cron_tools::reply_excerpt(&reply)),
                    None,
                    None,
                    &trigger_source,
                    Some(&ticket.id),
                );
                let _ = state.tickets.update(&ticket.id, |t| {
                    t.state = TicketState::Done;
                    if no_tool_calls {
                        t.outcome_note =
                            Some("completed_without_tool_calls".to_string());
                    }
                });
                return;
            };
            // Delivery effect: persist the reply on the ticket
            // BEFORE the send, then send through the SAME
            // persist→attempted→send→confirm helper the channel
            // path uses (`deliver_ticket_reply`, F1) — a crash in
            // the send window now leaves `attempted` on the ticket,
            // so boot recovery parks it as unconfirmed instead of
            // resending it.
            let _ = state.tickets.update(&ticket.id, |t| {
                t.delivery.status = DeliveryStatus::Pending;
                t.delivery.reply_text = Some(cap_reply(&reply));
                if no_tool_calls {
                    t.outcome_note =
                        Some("completed_without_tool_calls".to_string());
                }
            });
            let Some((channel, chat_id)) = cron_tools::parse_deliver_target(&target) else {
                let delivery = format!("failed: malformed deliver_to '{target}'");
                record(
                    state,
                    job,
                    CronOutcomeStatus::Ok,
                    started,
                    Some(cron_tools::reply_excerpt(&reply)),
                    None,
                    Some(delivery.clone()),
                    &trigger_source,
                    Some(&ticket.id),
                );
                let now = now_epoch();
                let _ = state.tickets.update(&ticket.id, |t| {
                    t.delivery.status = DeliveryStatus::Pending;
                    t.delivery.attempts += 1;
                    t.delivery.last_error = Some(delivery);
                    t.state = TicketState::Failed;
                    t.next_attempt_at =
                        Some(now + super::tickets::send_backoff_secs(t.delivery.attempts));
                });
                return;
            };
            if reply.trim().is_empty() {
                record(
                    state,
                    job,
                    CronOutcomeStatus::Ok,
                    started,
                    Some(cron_tools::reply_excerpt(&reply)),
                    None,
                    Some("skipped: reply was empty".to_string()),
                    &trigger_source,
                    Some(&ticket.id),
                );
                let _ = state.tickets.update(&ticket.id, |t| {
                    t.delivery.status = DeliveryStatus::None;
                    t.delivery.reply_text = None;
                    t.state = TicketState::Done;
                });
                return;
            }
            let outcome =
                channel_runner::deliver_ticket_reply(state, &ticket.id, channel, chat_id).await;
            // The helper has already settled the ticket (done /
            // send-retry failed / needs_human). Derive the recorded
            // delivery string from its result + the ticket's error.
            let after = state.tickets.get(&ticket.id);
            let delivery = match outcome {
                channel_runner::Outcome::Replied => {
                    state.api_log(format!("cron {}: delivered reply to {target}", job.id));
                    "sent".to_string()
                }
                _ => {
                    let err = after
                        .as_ref()
                        .and_then(|t| t.delivery.last_error.clone())
                        .unwrap_or_else(|| "send failed".to_string());
                    state.api_log(format!(
                        "cron {}: delivery to {target} failed: {err}",
                        job.id
                    ));
                    format!("failed: {err}")
                }
            };
            record(
                state,
                job,
                CronOutcomeStatus::Ok,
                started,
                Some(cron_tools::reply_excerpt(&reply)),
                None,
                Some(delivery),
                &trigger_source,
                Some(&ticket.id),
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
                Some(&ticket.id),
            );
            let _ = state.tickets.update(&ticket.id, |t| {
                t.state = TicketState::NeedsHuman;
                t.blocked_reason = Some("not_configured".to_string());
                t.next_attempt_at = None;
            });
        }
        Err(BotTurnError::Busy) => {
            state.api_log(format!(
                "cron {}: skipped — bot '{}' is mid-turn",
                job.id, job.bot_id
            ));
            // No outcome yet: Busy retries via the ticket; the
            // outcome is recorded once if retries exhaust.
            let updated = state.tickets.fail_attempt(
                &ticket.id,
                &format!("bot '{}' is mid-turn", job.bot_id),
                "busy_exhausted",
            );
            if updated.is_some_and(|t| t.state == TicketState::NeedsHuman) {
                record(
                    state,
                    job,
                    CronOutcomeStatus::Busy,
                    started,
                    None,
                    Some(format!("bot '{}' is mid-turn", job.bot_id)),
                    None,
                    &trigger_source,
                    Some(&ticket.id),
                );
            }
        }
        Err(BotTurnError::FailedWithLlm { msg, .. }) => {
            state.api_log(format!("cron {}: turn failed: {msg}", job.id));
            let updated =
                state
                    .tickets
                    .fail_attempt(&ticket.id, &msg, "turn_failed_exhausted");
            if updated.is_some_and(|t| t.state == TicketState::NeedsHuman) {
                record(
                    state,
                    job,
                    CronOutcomeStatus::Error,
                    started,
                    None,
                    Some(msg),
                    None,
                    &trigger_source,
                    Some(&ticket.id),
                );
            }
        }
        Err(BotTurnError::Failed(msg)) => {
            state.api_log(format!("cron {}: turn failed: {msg}", job.id));
            let updated =
                state
                    .tickets
                    .fail_attempt(&ticket.id, &msg, "turn_failed_exhausted");
            if updated.is_some_and(|t| t.state == TicketState::NeedsHuman) {
                record(
                    state,
                    job,
                    CronOutcomeStatus::Error,
                    started,
                    None,
                    Some(msg),
                    None,
                    &trigger_source,
                    Some(&ticket.id),
                );
            }
        }
    }
}

/// Pump entry for a routine ticket whose turn already produced a
/// persisted reply but whose delivery failed: retry the SEND only,
/// through the shared ticketed delivery in the channel runner.
pub(crate) async fn retry_ticket_delivery(state: &AppState, ticket: &Ticket) {
    let _ = state.tickets.transition(
        &ticket.id,
        &[TicketState::Claimed],
        TicketState::Running,
        "delivery_retry",
    );
    let Some(job_id) = ticket.job_id.as_deref() else {
        return;
    };
    let jobs = cron_tools::list_jobs_at(&super::state::dias_home_dir(), None);
    let Some(job) = jobs.into_iter().find(|j| j.id == job_id) else {
        let _ = state.tickets.update(&ticket.id, |t| {
            t.state = TicketState::NeedsHuman;
            t.blocked_reason = Some("job_missing".to_string());
        });
        return;
    };
    let Some(target) = job.deliver_to.as_deref() else {
        let _ = state.tickets.update(&ticket.id, |t| {
            t.delivery.status = DeliveryStatus::None;
            t.state = TicketState::Done;
        });
        record_settled_delivery(state, &job, ticket);
        return;
    };
    let Some((channel, chat_id)) = cron_tools::parse_deliver_target(target) else {
        let _ = state.tickets.update(&ticket.id, |t| {
            t.delivery.status = DeliveryStatus::Unknown;
            t.state = TicketState::NeedsHuman;
            t.blocked_reason = Some("delivery_failed".to_string());
        });
        record_settled_delivery(state, &job, ticket);
        return;
    };
    channel_runner::deliver_ticket_reply(state, &ticket.id, channel, chat_id).await;
    // F1: if the first fire crashed before its outcome was
    // recorded, THIS resolution is where the outcome lands —
    // exactly once (record() dedupes by ticket id).
    record_settled_delivery(state, &job, ticket);
}

/// Record the fire's outcome from a settled delivery retry, but
/// only when the original fire never recorded one (its
/// `outcome_recorded` flag is unset). The delivery string reflects
/// the ticket's final delivery state; an outcome recorded by the
/// original fire (e.g. `failed: …` at turn resolution) is never
/// amended, per DESIGN §3.
fn record_settled_delivery(state: &AppState, job: &CronJob, ticket: &Ticket) {
    let Some(current) = state.tickets.get(&ticket.id) else {
        return;
    };
    if current.outcome_recorded {
        return;
    }
    let trigger_source = current
        .trigger_source
        .clone()
        .unwrap_or_else(|| "schedule".to_string());
    let delivery = match current.delivery.status {
        DeliveryStatus::Confirmed => Some("sent".to_string()),
        DeliveryStatus::None => None,
        _ => Some(format!(
            "failed: {}",
            current
                .delivery
                .last_error
                .clone()
                .unwrap_or_else(|| "delivery failed".to_string())
        )),
    };
    let excerpt = current
        .delivery
        .reply_text
        .as_deref()
        .map(cron_tools::reply_excerpt);
    record(
        state,
        job,
        CronOutcomeStatus::Ok,
        Instant::now(),
        excerpt,
        None,
        delivery,
        &trigger_source,
        Some(&ticket.id),
    );
}

/// F1 sweep (called from the ticket pump): terminal routine
/// tickets whose fire crashed before recording its outcome get it
/// recorded here — exactly once, keyed by the ticket. The outcome
/// is reconstructed from the ticket's terminal state; tickets
/// whose outcome cannot be reconstructed (still in flight, or a
/// non-terminal resolution the live paths own) are left alone.
pub(crate) fn sweep_unrecorded_outcomes(state: &AppState) {
    let tickets = state
        .tickets
        .list(&super::tickets::TicketFilter::default());
    for ticket in tickets {
        if ticket.outcome_recorded
            || ticket.outcome_note.as_deref() == Some("discarded_by_human")
        {
            continue;
        }
        if !matches!(
            ticket.kind,
            super::tickets::TicketKind::RoutineSchedule
                | super::tickets::TicketKind::RoutineChannel
                | super::tickets::TicketKind::RoutineWebhook
                | super::tickets::TicketKind::RoutineEmail
                | super::tickets::TicketKind::RoutineWebChange
                | super::tickets::TicketKind::RoutineLocation
                | super::tickets::TicketKind::RoutineTest
        ) {
            continue;
        }
        let Some((status, error, delivery)) = terminal_outcome_for(&ticket) else {
            continue;
        };
        let Some(job_id) = ticket.job_id.as_deref() else {
            continue;
        };
        let jobs = cron_tools::list_jobs_at(&super::state::dias_home_dir(), None);
        let Some(job) = jobs.into_iter().find(|j| j.id == job_id) else {
            continue;
        };
        let trigger_source = ticket
            .trigger_source
            .clone()
            .unwrap_or_else(|| "schedule".to_string());
        let excerpt = ticket
            .delivery
            .reply_text
            .as_deref()
            .map(cron_tools::reply_excerpt);
        record(
            state,
            &job,
            status,
            Instant::now(),
            excerpt,
            error,
            delivery,
            &trigger_source,
            Some(&ticket.id),
        );
    }
}

/// Grace before a claimed schedule slot with no ticket is
/// declared missed (see [`sweep_missed_schedule_slots`]): the
/// claim → intake hop is one spawned task in-process, so two
/// minutes is far beyond any live claim — and far below the
/// 5-minute minimum interval, so a missed slot is always caught
/// well before the job's next slot arrives.
const MISSED_SLOT_GRACE_SECS: i64 = 120;

/// Missed-slot sweep (called from the ticket pump, next to the
/// F1 sweep): the scheduler's claim persists `last_run_at` /
/// `next_run_at` in crons.json BEFORE the fire intakes its
/// ticket in tickets.json — two files, no shared transaction. A
/// host crash inside that window consumed the slot with no
/// ticket and no history: the run vanished silently, and no
/// other mechanism could see it (the F1 sweep and boot recovery
/// only ever heal tickets that exist). This sweep detects
/// exactly that shape — a claimed slot older than the grace
/// bound with neither a ticket nor a recorded outcome — and
/// records the truth: a `Skipped` outcome (neutral for the
/// failure streak — the job did nothing wrong, the host died)
/// keyed by the slot's deterministic ticket id, so the
/// recording dedupes on later passes exactly like a real fire's.
pub(crate) fn sweep_missed_schedule_slots(state: &AppState) {
    let now = now_epoch();
    let jobs = cron_tools::list_jobs_at(&super::state::dias_home_dir(), None);
    for job in &jobs {
        // Only scheduler-claimed slots can be missed this way:
        // event-triggered jobs are never claimed, and a
        // web-change job's schedule is its check interval (the
        // check clock advancing without a fire is by design,
        // and a detected change re-intakes by content hash).
        if job.schedule.is_none()
            || matches!(job.trigger, Some(cron_tools::CronTrigger::WebChange { .. }))
        {
            continue;
        }
        let Some(slot) = job.last_run_at else {
            continue;
        };
        if now - slot < MISSED_SLOT_GRACE_SECS {
            continue;
        }
        let tid = super::tickets::schedule_ticket_id(&job.id, slot);
        if state.tickets.get(&tid).is_some() {
            continue; // intaked — the ticket's own lifecycle owns it
        }
        if job
            .history
            .iter()
            .any(|o| o.ticket_id.as_deref() == Some(tid.as_str()))
        {
            continue; // already recorded (a real fire, or this sweep)
        }
        state.api_log(format!(
            "cron {}: schedule slot {slot} was claimed but never fired \
             (host stopped between claim and intake) — recorded as missed",
            job.id
        ));
        record(
            state,
            job,
            CronOutcomeStatus::Skipped,
            Instant::now(),
            None,
            Some(
                "missed run: the host stopped after this slot was claimed, \
                 before the run started"
                    .to_string(),
            ),
            None,
            "schedule",
            Some(&tid),
        );
    }
}

/// Pure reconstruction of a terminal routine ticket's outcome
/// (F1 sweep): `None` when the ticket is not in a terminal state
/// whose outcome is fully determined by the ticket itself.
fn terminal_outcome_for(
    ticket: &Ticket,
) -> Option<(CronOutcomeStatus, Option<String>, Option<String>)> {
    let err = ticket.last_error.clone();
    match ticket.blocked_reason.as_deref() {
        Some("bot_missing") if ticket.state == TicketState::NeedsHuman => {
            return Some((CronOutcomeStatus::Error, err, None));
        }
        Some("not_configured") if ticket.state == TicketState::NeedsHuman => {
            return Some((
                CronOutcomeStatus::Skipped,
                Some("no LLM provider configured".to_string()),
                None,
            ));
        }
        Some("turn_failed_exhausted") if ticket.state == TicketState::NeedsHuman => {
            return Some((CronOutcomeStatus::Error, err, None));
        }
        Some("busy_exhausted") if ticket.state == TicketState::NeedsHuman => {
            return Some((CronOutcomeStatus::Busy, err, None));
        }
        _ => {}
    }
    match (ticket.state, ticket.delivery.status) {
        (TicketState::Done, DeliveryStatus::Confirmed) => {
            Some((CronOutcomeStatus::Ok, None, Some("sent".to_string())))
        }
        (TicketState::Done, DeliveryStatus::None) => {
            Some((CronOutcomeStatus::Ok, None, None))
        }
        (TicketState::NeedsHuman, DeliveryStatus::Unknown) => Some((
            CronOutcomeStatus::Ok,
            None,
            Some(format!(
                "failed: {}",
                ticket
                    .delivery
                    .last_error
                    .clone()
                    .unwrap_or_else(|| "delivery unconfirmed".to_string())
            )),
        )),
        _ => None,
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
    ticket_id: Option<&str>,
) {
    let outcome = CronOutcome {
        at: now_epoch(),
        status,
        duration_ms: started.elapsed().as_millis() as u64,
        reply_excerpt,
        error,
        delivery,
        trigger_source: Some(trigger_source.to_string()),
        ticket_id: ticket_id.map(|s| s.to_string()),
    };
    let path = cron_tools::crons_path();
    // Exactly-once per ticket (F1): ticketed outcomes go through
    // the deduping record (job history checked under the file
    // lock); the ticket's `outcome_recorded` flag is set only
    // after the record attempt succeeds, so a crash in between is
    // healed by the dedupe check (or the pump sweep), never by a
    // second append.
    let recorded = match ticket_id {
        Some(_) => cron_tools::record_outcome_once_at(&path, &job.id, outcome)
            .map(|opt| opt.map(|(job, _newly)| job)),
        None => cron_tools::record_outcome_at(&path, &job.id, outcome),
    };
    match recorded {
        Ok(Some(updated)) => {
            if let Some(tid) = ticket_id {
                let _ = state.tickets.update(tid, |t| {
                    t.outcome_recorded = true;
                });
            }
            if !updated.enabled {
                if let Some(reason) = &updated.disabled_reason {
                    state.api_log(format!("cron {}: {reason}", job.id));
                }
            }
        }
        Ok(None) => {
            if let Some(tid) = ticket_id {
                let _ = state.tickets.update(tid, |t| {
                    t.outcome_recorded = true;
                });
            }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::tickets::{Delivery, NewTicket, TicketKind};

    fn routine_ticket(state: TicketState, status: DeliveryStatus) -> Ticket {
        let new = NewTicket::routine_schedule("bot1", "job1", 100, "prompt".to_string());
        Ticket {
            id: new.id,
            kind: TicketKind::RoutineSchedule,
            state,
            bot_id: "bot1".to_string(),
            session_id: "cron_job1".to_string(),
            channel: None,
            chat_id: None,
            sender: None,
            job_id: Some("job1".to_string()),
            trigger_source: Some("schedule".to_string()),
            msg: None,
            prompt: Some("prompt".to_string()),
            delivery: Delivery {
                status,
                reply_text: Some("reply".to_string()),
                attempts: 1,
                last_error: None,
            },
            attempts: 1,
            next_attempt_at: None,
            last_error: None,
            outcome_note: None,
            blocked_reason: None,
            outcome_recorded: false,
            attention: None,
            created_at: 100,
            updated_at: 100,
            history: Vec::new(),
        }
    }

    #[test]
    fn terminal_outcome_reconstruction_covers_crash_windows() {
        // Crash after the send confirmed but before record():
        // done + confirmed reconstructs as Ok / sent.
        let t = routine_ticket(TicketState::Done, DeliveryStatus::Confirmed);
        let (status, err, delivery) = terminal_outcome_for(&t).expect("reconstructable");
        assert_eq!(status, CronOutcomeStatus::Ok);
        assert_eq!(err, None);
        assert_eq!(delivery.as_deref(), Some("sent"));
        // Crash in the send window: boot recovery parks the
        // ticket needs_human + unknown → Ok / failed.
        let t = routine_ticket(TicketState::NeedsHuman, DeliveryStatus::Unknown);
        let (status, _, delivery) = terminal_outcome_for(&t).expect("reconstructable");
        assert_eq!(status, CronOutcomeStatus::Ok);
        assert!(delivery.unwrap().starts_with("failed:"));
        // In-flight tickets are NOT reconstructed (live paths own them).
        let t = routine_ticket(TicketState::Running, DeliveryStatus::Attempted);
        assert!(terminal_outcome_for(&t).is_none());
        let t = routine_ticket(TicketState::Failed, DeliveryStatus::Pending);
        assert!(terminal_outcome_for(&t).is_none());
        // Exhausted turn failure reconstructs as Error.
        let mut t = routine_ticket(TicketState::NeedsHuman, DeliveryStatus::None);
        t.blocked_reason = Some("turn_failed_exhausted".to_string());
        t.last_error = Some("dias".to_string());
        let (status, err, _) = terminal_outcome_for(&t).expect("reconstructable");
        assert_eq!(status, CronOutcomeStatus::Error);
        assert_eq!(err.as_deref(), Some("dias"));
    }

    // -- watchdog-cut routine turns (BITE 1) --------------------------

    use std::sync::Arc;

    /// RAII guard: point `$DIAS_HOME` at a fresh temp dir (restored
    /// on drop), serialized through the process-global env lock —
    /// the same pattern as the routes::bots tests.
    struct TempHome {
        _guard: tokio::sync::MutexGuard<'static, ()>,
        dir: tempfile::TempDir,
        prev: Option<String>,
    }

    impl TempHome {
        async fn set() -> Self {
            let guard = crate::connectors::TEST_ENV_LOCK.lock().await;
            let dir = tempfile::tempdir().unwrap();
            let prev = std::env::var("DIAS_HOME").ok();
            std::env::set_var("DIAS_HOME", dir.path());
            Self { _guard: guard, dir, prev }
        }
    }

    impl Drop for TempHome {
        fn drop(&mut self) {
            match &self.prev {
                Some(v) => std::env::set_var("DIAS_HOME", v),
                None => std::env::remove_var("DIAS_HOME"),
            }
        }
    }

    /// Harness double whose every turn ends watchdog-cut (the
    /// wiring layer stamps the stop reason into the errors map —
    /// this is exactly the shape `run_bot_message_turn` reads).
    struct WatchdogCutHarness;

    impl crate::server::Harness for WatchdogCutHarness {
        fn is_configured(&self) -> bool {
            true
        }
        fn run_turn(
            &self,
            _req: crate::server::state::TurnRequest,
        ) -> crate::server::BoxFuture<
            '_,
            Result<crate::server::state::TurnResult, crate::server::state::TurnError>,
        > {
            Box::pin(async move {
                let mut errors = serde_json::Map::new();
                errors.insert(
                    "watchdog".to_string(),
                    serde_json::Value::String("watchdog:no_progress".to_string()),
                );
                Ok(crate::server::state::TurnResult {
                    reply: "Lượt này đã bị cắt bởi watchdog của Dias: no progress for 150s while in tool_call:shell_run.".to_string(),
                    strategy: "react".to_string(),
                    errors,
                })
            })
        }
    }

    /// Harness double whose turn ends UNSUCCESSFUL in the shape
    /// the wiring layer produces for a truthful abort (bug hunt
    /// 2026-11-05, Bug B): the reply is the abort text and the
    /// errors map carries the `unsuccessful` stop reason — the
    /// harness flagged the turn failed, so the cron record must
    /// not read Ok.
    struct UnsuccessfulHarness;

    impl crate::server::Harness for UnsuccessfulHarness {
        fn is_configured(&self) -> bool {
            true
        }
        fn run_turn(
            &self,
            _req: crate::server::state::TurnRequest,
        ) -> crate::server::BoxFuture<
            '_,
            Result<crate::server::state::TurnResult, crate::server::state::TurnError>,
        > {
            Box::pin(async move {
                let mut errors = serde_json::Map::new();
                errors.insert(
                    "unsuccessful".to_string(),
                    serde_json::Value::String("early_exit:repeated_tool_calls".to_string()),
                );
                Ok(crate::server::state::TurnResult {
                    reply: "Turn stopped early (early_exit:repeated_tool_calls) before the task completed.".to_string(),
                    strategy: "react".to_string(),
                    errors,
                })
            })
        }
    }

    fn watchdog_test_state() -> AppState {
        test_state_with(Arc::new(WatchdogCutHarness))
    }

    fn test_state_with(harness: Arc<dyn crate::server::Harness>) -> AppState {
        use std::sync::Mutex as StdMutex;
        AppState {
            harness,
            tools: Arc::new(crate::server::defaults::EmptyToolRegistry),
            providers: Arc::new(crate::server::defaults::StaticProviderRegistry::default()),
            storage: Arc::new(crate::server::defaults::MemoryStorage::new()),
            updater: Arc::new(crate::server::defaults::GithubUpdater::new("test")),
            channels: Arc::new(crate::server::channels::FileChannelRegistry::new()),
            channel_adapters: Arc::new(crate::server::channels::adapter::AdapterRegistry::default()),
            version: "test".to_string(),
            start: std::time::Instant::now(),
            skills_dir: None,
            log: Arc::new(StdMutex::new(std::collections::VecDeque::new())),
            turn: Arc::new(crate::server::state::TurnLocks::new()),
            pool: Arc::new(crate::server::state::TurnPool::new()),
            daemon_wired: false,
            api_port: 18081,
            instance_id: "test-instance".to_string(),
            mcp: dias_mcp::McpManager::new(),
            tickets: Arc::new(crate::server::tickets::TicketStore::in_memory()),
        }
    }

    #[tokio::test]
    async fn watchdog_cut_routine_turn_lands_needs_human_with_reason() {
        let home = TempHome::set().await;
        let state = watchdog_test_state();
        let bot = state
            .storage
            .create_bot(crate::server::state::NewBot {
                name: "RoutineBot".to_string(),
                description: String::new(),
                system_prompt: "You are RoutineBot.".to_string(),
                avatar_emoji: "🤖".to_string(),
                avatar_variant: None,
                avatar_color: None,
                allowed_tools: None,
                denied_tools: None,
                channel_bindings: None,
                skill_names: Vec::new(),
                provider_id: None,
                model: None,
                template_key: None,
            })
            .expect("create bot");
        // Seed the job file directly (add_job_at validates the bot
        // against the on-disk store; this test's bot lives in the
        // in-memory store). crons.json wraps the jobs in an object.
        let job = CronJob {
            id: "job_watchdog_1".to_string(),
            bot_id: bot.id.clone(),
            name: None,
            prompt: "do the routine thing".to_string(),
            schedule: Some(cron_tools::CronSchedule::EveryMinutes { minutes: 60 }),
            trigger: None,
            accept_mode: cron_tools::AcceptMode::Auto,
            enabled: true,
            paused: false,
            created_at: 1_700_000_000,
            last_run_at: None,
            next_run_at: 0,
            deliver_to: None,
            consecutive_failures: 0,
            disabled_reason: None,
            source_stuck: None,
            history: Vec::new(),
        };
        std::fs::write(
            home.dir.path().join("crons.json"),
            serde_json::to_string(&serde_json::json!({ "jobs": [job.clone()] })).unwrap(),
        )
        .expect("seed crons.json");
        // Claim + run the ticket exactly as the fire path does.
        let intake = state
            .tickets
            .intake(NewTicket::routine_schedule(&bot.id, &job.id, 100, job.prompt.clone()));
        let ticket = intake.ticket;
        assert!(state.tickets.claim_one(&ticket.id, 100).is_some());
        let _ = state.tickets.transition(
            &ticket.id,
            &[TicketState::Claimed],
            TicketState::Running,
            "fire",
        );
        let ticket = state.tickets.get(&ticket.id).expect("ticket stored");

        execute_ticket(&state, &job, &ticket).await;

        // The ticket reflects the cut: needs-human with the reason,
        // NOT still running (zombie recovery never gets a say — the
        // watchdog path resolved it) and no re-drive scheduled.
        let after = state.tickets.get(&ticket.id).expect("ticket stored");
        assert_eq!(after.state, TicketState::NeedsHuman);
        assert_eq!(after.blocked_reason.as_deref(), Some("watchdog_cut"));
        let last_error = after.last_error.clone().unwrap_or_default();
        assert!(last_error.contains("watchdog:no_progress"), "last_error: {last_error}");
        assert!(after.next_attempt_at.is_none());
        // The run's CronOutcome was recorded once, as an error
        // carrying the cut — the routine's visible record.
        let jobs = cron_tools::list_jobs_at(home.dir.path(), None);
        let job_after = jobs.iter().find(|j| j.id == job.id).expect("job listed");
        let outcomes: Vec<_> = job_after
            .history
            .iter()
            .filter(|o| o.ticket_id.as_deref() == Some(ticket.id.as_str()))
            .collect();
        assert_eq!(outcomes.len(), 1, "exactly one outcome for the ticket");
        assert_eq!(outcomes[0].status, CronOutcomeStatus::Error);
        assert!(
            outcomes[0].error.clone().unwrap_or_default().contains("watchdog"),
            "outcome error: {:?}",
            outcomes[0].error
        );
    }

    #[tokio::test]
    async fn unsuccessful_routine_turn_is_not_recorded_ok() {
        // Bug hunt 2026-11-05, Bug B (fake success): the harness
        // flagged this turn unsuccessful (truthful abort), but
        // pre-fix the cron path only special-cased watchdog cuts —
        // the ticket went Done and the job recorded Ok.
        let home = TempHome::set().await;
        let state = test_state_with(Arc::new(UnsuccessfulHarness));
        let bot = state
            .storage
            .create_bot(crate::server::state::NewBot {
                name: "RoutineBot".to_string(),
                description: String::new(),
                system_prompt: "You are RoutineBot.".to_string(),
                avatar_emoji: "🤖".to_string(),
                avatar_variant: None,
                avatar_color: None,
                allowed_tools: None,
                denied_tools: None,
                channel_bindings: None,
                skill_names: Vec::new(),
                provider_id: None,
                model: None,
                template_key: None,
            })
            .expect("create bot");
        let job = CronJob {
            id: "job_unsuccessful_1".to_string(),
            bot_id: bot.id.clone(),
            name: None,
            prompt: "do the routine thing".to_string(),
            schedule: Some(cron_tools::CronSchedule::EveryMinutes { minutes: 60 }),
            trigger: None,
            accept_mode: cron_tools::AcceptMode::Auto,
            enabled: true,
            paused: false,
            created_at: 1_700_000_000,
            last_run_at: None,
            next_run_at: 0,
            deliver_to: None,
            consecutive_failures: 0,
            disabled_reason: None,
            source_stuck: None,
            history: Vec::new(),
        };
        std::fs::write(
            home.dir.path().join("crons.json"),
            serde_json::to_string(&serde_json::json!({ "jobs": [job.clone()] })).unwrap(),
        )
        .expect("seed crons.json");
        let intake = state
            .tickets
            .intake(NewTicket::routine_schedule(&bot.id, &job.id, 100, job.prompt.clone()));
        let ticket = intake.ticket;
        assert!(state.tickets.claim_one(&ticket.id, 100).is_some());
        let _ = state.tickets.transition(
            &ticket.id,
            &[TicketState::Claimed],
            TicketState::Running,
            "fire",
        );
        let ticket = state.tickets.get(&ticket.id).expect("ticket stored");

        execute_ticket(&state, &job, &ticket).await;

        // The ticket resolves like a watchdog cut: needs-human
        // with the unsuccessful reason recorded — never Done/Ok.
        let after = state.tickets.get(&ticket.id).expect("ticket stored");
        assert_eq!(after.state, TicketState::NeedsHuman);
        assert_eq!(after.blocked_reason.as_deref(), Some("turn_unsuccessful"));
        let last_error = after.last_error.clone().unwrap_or_default();
        assert!(
            last_error.contains("early_exit:repeated_tool_calls"),
            "last_error: {last_error}"
        );
        assert!(after.next_attempt_at.is_none());
        let jobs = cron_tools::list_jobs_at(home.dir.path(), None);
        let job_after = jobs.iter().find(|j| j.id == job.id).expect("job listed");
        let outcomes: Vec<_> = job_after
            .history
            .iter()
            .filter(|o| o.ticket_id.as_deref() == Some(ticket.id.as_str()))
            .collect();
        assert_eq!(outcomes.len(), 1, "exactly one outcome for the ticket");
        assert_eq!(outcomes[0].status, CronOutcomeStatus::Error);
    }

    // -- missed schedule slots (claim → intake crash window) ----------

    fn missed_slot_job(id: &str, slot: i64) -> CronJob {
        CronJob {
            id: id.to_string(),
            bot_id: "bot_missed".to_string(),
            name: None,
            prompt: "do the routine thing".to_string(),
            schedule: Some(cron_tools::CronSchedule::EveryMinutes { minutes: 30 }),
            trigger: None,
            accept_mode: cron_tools::AcceptMode::Auto,
            enabled: true,
            paused: false,
            created_at: 1_700_000_000,
            last_run_at: Some(slot),
            next_run_at: slot + 1800,
            deliver_to: None,
            consecutive_failures: 0,
            disabled_reason: None,
            source_stuck: None,
            history: Vec::new(),
        }
    }

    #[tokio::test]
    async fn missed_slot_sweep_records_a_truthful_skipped_outcome_once() {
        let home = TempHome::set().await;
        let state = watchdog_test_state();
        let now = now_epoch();
        let slot = now - 3600; // claimed an hour ago, never intaked
        let job = missed_slot_job("job_missed_1", slot);
        std::fs::write(
            home.dir.path().join("crons.json"),
            serde_json::to_string(&serde_json::json!({ "jobs": [job] })).unwrap(),
        )
        .expect("seed crons.json");

        sweep_missed_schedule_slots(&state);

        let jobs = cron_tools::list_jobs_at(home.dir.path(), None);
        let after = jobs.iter().find(|j| j.id == "job_missed_1").expect("job listed");
        assert_eq!(after.history.len(), 1, "the missed slot is recorded");
        let outcome = &after.history[0];
        assert_eq!(outcome.status, CronOutcomeStatus::Skipped);
        assert_eq!(outcome.trigger_source.as_deref(), Some("schedule"));
        assert_eq!(
            outcome.ticket_id.as_deref(),
            Some(crate::server::tickets::schedule_ticket_id("job_missed_1", slot).as_str())
        );
        assert!(
            outcome.error.clone().unwrap_or_default().contains("missed run"),
            "outcome error: {:?}",
            outcome.error
        );
        // Neutral for the health ledger: no streak, no disable.
        assert_eq!(after.consecutive_failures, 0);
        assert!(after.enabled);

        // A second sweep pass records nothing new.
        sweep_missed_schedule_slots(&state);
        let jobs = cron_tools::list_jobs_at(home.dir.path(), None);
        let after = jobs.iter().find(|j| j.id == "job_missed_1").expect("job listed");
        assert_eq!(after.history.len(), 1, "recorded exactly once");
    }

    #[tokio::test]
    async fn missed_slot_sweep_leaves_live_and_ticketed_slots_alone() {
        let home = TempHome::set().await;
        let state = watchdog_test_state();
        let now = now_epoch();
        // Inside the grace bound: the claim may still be on its
        // way to intake — never judged.
        let fresh = missed_slot_job("job_fresh_1", now - 10);
        // Past the grace bound, but the ticket EXISTS (intaked,
        // awaiting the pump): its own lifecycle owns the slot.
        let ticketed = missed_slot_job("job_ticketed_1", now - 3600);
        std::fs::write(
            home.dir.path().join("crons.json"),
            serde_json::to_string(&serde_json::json!({ "jobs": [fresh, ticketed.clone()] }))
                .unwrap(),
        )
        .expect("seed crons.json");
        let intake = state.tickets.intake(NewTicket::routine_schedule(
            "bot_missed",
            "job_ticketed_1",
            now - 3600,
            ticketed.prompt.clone(),
        ));
        assert!(intake.created);

        sweep_missed_schedule_slots(&state);

        let jobs = cron_tools::list_jobs_at(home.dir.path(), None);
        for id in ["job_fresh_1", "job_ticketed_1"] {
            let job = jobs.iter().find(|j| j.id == id).expect("job listed");
            assert!(job.history.is_empty(), "{id} must not gain a missed outcome");
        }
    }
}
