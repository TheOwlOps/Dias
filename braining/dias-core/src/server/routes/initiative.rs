//! Initiative-lite routes (see `server::initiative` for the
//! policy module):
//!
//! - `GET /api/bots/{id}/initiative?session=<session_id>` — the
//!   conversation's current suggestion card, materializing one
//!   from durable signals when the gates allow. This read is the
//!   ONLY generation seam (lazy materialization): nothing is ever
//!   generated in the background.
//! - `POST /api/bots/{id}/initiative/{sid}/accept` — record the
//!   owner's accept. Accept RUNS NOTHING: the desktop sends the
//!   suggestion's prompt through the ordinary message route, so
//!   the accepted suggestion is a normal turn under every normal
//!   policy (payment-shaped work still parks for approval).
//! - `POST /api/bots/{id}/initiative/{sid}/dismiss` — record the
//!   dismissal; the source event never produces a card again.
//!
//! The global default lives next to the attention settings:
//! `GET/PUT /api/settings/initiative` (routes::misc).

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use axum::{
    extract::{Path, Query, State},
    Json,
};
use serde_json::{json, Value};

use super::super::{
    initiative as ini,
    state::{dias_home_dir, now_epoch, AppState},
    ApiError,
};

/// Serializes the store's read→plan→write so two conversations
/// evaluating at the same moment can never both materialize a
/// card off the same store snapshot.
fn store_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

/// The config + per-bot gate, shared by the read and the routes
/// that report it.
fn enabled_for(state: &AppState, bot_id: &str) -> Option<bool> {
    let bot = state.storage.get_bot(bot_id)?;
    let (config, _bad) = ini::config_from_raw(state.storage.initiative_config_raw().as_deref());
    Some(ini::effective_enabled(&config, bot.initiative_enabled))
}

/// `GET /api/bots/{id}/initiative?session=<session_id>` →
/// `{ok: true, enabled, suggestion}` where `suggestion` is the
/// card view or `null`. Unknown bot → 404; missing/blank session
/// → 400 (a suggestion belongs to exactly one conversation).
pub async fn get_bot_initiative(
    State(state): State<AppState>,
    Path(bot_id): Path<String>,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Json<Value>, ApiError> {
    let Some(enabled) = enabled_for(&state, &bot_id) else {
        return Err(ApiError::not_found(format!("bot not found: '{bot_id}'")));
    };
    let session_id = match params.get("session") {
        Some(s) if !s.trim().is_empty() => s.trim().to_string(),
        _ => {
            return Err(ApiError::bad_request(
                "session query parameter is required",
            ))
        }
    };
    if !enabled {
        return Ok(Json(json!({
            "ok": true,
            "enabled": false,
            "suggestion": Value::Null,
        })));
    }
    let home = dias_home_dir();
    let now = now_epoch();
    let _guard = store_lock().lock().unwrap_or_else(|p| p.into_inner());
    let mut data = ini::load_data(&home);
    // An already-pending card is served without touching the
    // signal sources at all.
    let pending = data.suggestions.iter().find(|s| {
        s.bot_id == bot_id && s.session_id == session_id && s.status == ini::SuggestionStatus::Pending
    });
    let suggestion = if let Some(pending) = pending {
        Some(pending.view())
    } else {
        let jobs = crate::harness::subagent::list_jobs_for_bot(&bot_id);
        let crons = crate::tools::cron::list_jobs_at(&home, Some(&bot_id));
        let mut signals = ini::signals_from_subagent_jobs(&jobs, &session_id, now);
        signals.extend(ini::signals_from_cron_jobs(&crons, &bot_id, &session_id, now));
        // P5: unfinished work — this conversation's open plan, and
        // the bot's Goal Runner pause episodes.
        if let Some(plan) = crate::tools::plan::load_plan(&session_id) {
            signals.extend(ini::signals_from_open_plan(&plan, &session_id, now));
        }
        let pauses: Vec<(String, ini::RunnerPauseFact)> =
            crate::server::goal_runner::pause_facts()
                .into_iter()
                .map(|(bot, pause)| {
                    (
                        bot,
                        ini::RunnerPauseFact {
                            reason: pause.reason,
                            since: pause.since,
                            goal_title: pause.goal_title,
                        },
                    )
                })
                .collect();
        signals.extend(ini::signals_from_goal_runner_pauses(
            &pauses, &bot_id, &session_id, now,
        ));
        // Long runs that ended blocked on a human check: the
        // journal's durable marker is the fact source.
        let blocked_runs: Vec<(String, ini::LongRunChallengeFact)> =
            crate::server::long_runs::load_store()
                .runs
                .into_iter()
                .filter(|r| r.blocked_on_challenge)
                .map(|r| {
                    (
                        r.bot_id.clone(),
                        ini::LongRunChallengeFact {
                            run_id: r.id,
                            task: r.task,
                            ended_at: r.ended_at.unwrap_or(r.started_at),
                        },
                    )
                })
                .collect();
        signals.extend(ini::signals_from_long_run_challenge_blocks(
            &blocked_runs, &bot_id, &session_id, now,
        ));
        // Primary Bot P3: the two tier-A signals (a delegated DM
        // finished; a teammate keeps timing out). Facts are
        // gathered ONLY when this bot is the currently designated
        // primary — and they ride this route's ordinary gate
        // above: the primary gets no Initiative exception, so
        // with Initiative off for it (the default) nothing here
        // is even read (design §10.2-S1).
        if state.storage.primary_bot_id().as_deref() == Some(bot_id.as_str()) {
            let dm_facts: Vec<(String, ini::PrimaryDmFact)> =
                super::bots::primary_sent_dm_rows(&*state.storage, &bot_id)
                    .into_iter()
                    .map(|dm| {
                        (
                            dm.from_bot_id.clone(),
                            ini::PrimaryDmFact {
                                dm_id: dm.id,
                                to_bot_id: dm.to_bot_id,
                                to_bot_name: dm.to_bot_name,
                                task: dm.task,
                                status: dm.status.as_str().to_string(),
                                created_at: dm.created_at,
                            },
                        )
                    })
                    .collect();
            signals.extend(ini::signals_from_primary_dm_done(
                &dm_facts, &bot_id, &session_id, now,
            ));
            signals.extend(ini::signals_from_primary_dm_timeouts(
                &dm_facts, &bot_id, &session_id, now,
            ));
        }
        // Proactive Messages cross-check: an event this bot's
        // proactive ledger already SENT or DEFERRED must not also
        // materialize as a suggestion card (the proactive message
        // owns the event). The ledger is read through the
        // proactive module's pure loader — a missing file is an
        // empty ledger, so this is a no-op until the first
        // proactive message exists.
        let proactive_owned =
            crate::server::proactive::sent_or_deferred_dedupe_keys_at(&home);
        if !proactive_owned.is_empty() {
            signals.retain(|sig| !proactive_owned.contains(&sig.dedupe_key));
        }
        match ini::plan(&data, &bot_id, &session_id, &signals, now) {
            ini::Plan::Existing(existing) => Some(existing.view()),
            ini::Plan::Create(created, mark) => {
                let view = created.view();
                data.suggestions.push(created);
                data.surfaced.push(mark);
                if let Err(e) = ini::save_data(&home, &data) {
                    eprintln!("[dias-core] initiative store save failed: {e}");
                }
                Some(view)
            }
            ini::Plan::None => None,
        }
    };
    Ok(Json(json!({
        "ok": true,
        "enabled": true,
        "suggestion": suggestion.unwrap_or(Value::Null),
    })))
}

/// Shared accept/dismiss body: records the decision and returns
/// the decided suggestion's view. 404 when the suggestion is
/// unknown, belongs to another bot, or was already decided.
async fn decide_bot_initiative(
    state: &AppState,
    bot_id: &str,
    suggestion_id: &str,
    accept: bool,
) -> Result<Json<Value>, ApiError> {
    if state.storage.get_bot(bot_id).is_none() {
        return Err(ApiError::not_found(format!("bot not found: '{bot_id}'")));
    }
    let home = dias_home_dir();
    let _guard = store_lock().lock().unwrap_or_else(|p| p.into_inner());
    let mut data = ini::load_data(&home);
    match ini::decide(&mut data, bot_id, suggestion_id, accept, now_epoch()) {
        Some(decided) => {
            if let Err(e) = ini::save_data(&home, &data) {
                eprintln!("[dias-core] initiative store save failed: {e}");
            }
            Ok(Json(json!({
                "ok": true,
                "suggestion": decided.view(),
            })))
        }
        None => Err(ApiError::not_found(format!(
            "suggestion not found: '{suggestion_id}'"
        ))),
    }
}

/// `POST /api/bots/{id}/initiative/{sid}/accept` — record only;
/// the client runs the prompt as a normal turn (see module docs).
pub async fn accept_bot_initiative(
    State(state): State<AppState>,
    Path((bot_id, suggestion_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    decide_bot_initiative(&state, &bot_id, &suggestion_id, true).await
}

/// `POST /api/bots/{id}/initiative/{sid}/dismiss` — record only;
/// the source event is never offered again.
pub async fn dismiss_bot_initiative(
    State(state): State<AppState>,
    Path((bot_id, suggestion_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    decide_bot_initiative(&state, &bot_id, &suggestion_id, false).await
}
