//! Goal Runner routes (P1 + the P6 panel's backend):
//!
//! - `GET /api/bots/{id}/goal-runner` — the bot's runner config
//!   plus today's accounting (turns/tokens spent), the current
//!   pause episode, and the most recent run.
//! - `PUT /api/bots/{id}/goal-runner` — partial config update
//!   (the Goal panel's controls; absent keys keep their values,
//!   `quiet_start`/`quiet_end` accept `null` to clear).
//! - `POST /api/goal-runner/runs/{id}/cancel` — stop a running
//!   continuation through the existing turn-cancellation path.

use axum::{
    extract::{Path, State},
    Json,
};
use serde_json::{json, Value};

use super::super::{
    goal_runner as gr,
    state::{dias_home_dir, now_epoch, AppState},
    ApiError,
};

fn runner_view(state: &AppState, bot_id: &str) -> Result<Value, ApiError> {
    if state.storage.get_bot(bot_id).is_none() {
        return Err(ApiError::not_found(format!("bot not found: '{bot_id}'")));
    }
    let home = dias_home_dir();
    let store = gr::load_store_at(&home);
    let config = store.config_for(bot_id);
    let now = now_epoch();
    let day_start = gr::local_day_start(now);
    let pause = store.pauses.get(bot_id);
    let last_run = store.last_run(bot_id);
    Ok(json!({
        "ok": true,
        "config": config,
        "turns_today": store.turns_today(bot_id, day_start),
        "tokens_today": gr::tokens_today_for_bot(bot_id, day_start),
        "budget": gr::budget_view_at(&home, bot_id, now),
        "pause": pause,
        "last_run": last_run,
        "blocks": gr::runner_blocks_view_at(&home, bot_id),
    }))
}

/// `GET /api/bots/{id}/goal-runner`
pub async fn get_bot_goal_runner(
    State(state): State<AppState>,
    Path(bot_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    Ok(Json(runner_view(&state, &bot_id)?))
}

/// `PUT /api/bots/{id}/goal-runner` — partial update; returns the
/// same view as the GET so the panel re-renders from one shape.
pub async fn put_bot_goal_runner(
    State(state): State<AppState>,
    Path(bot_id): Path<String>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    if state.storage.get_bot(&bot_id).is_none() {
        return Err(ApiError::not_found(format!("bot not found: '{bot_id}'")));
    }
    let mut patch = gr::RunnerConfigPatch::default();
    if let Some(enabled) = body.get("enabled").and_then(Value::as_bool) {
        patch.enabled = Some(enabled);
    }
    if let Some(turns) = body.get("daily_turn_budget").and_then(Value::as_u64) {
        patch.daily_turn_budget = Some(turns.min(u32::MAX as u64) as u32);
    }
    if let Some(tokens) = body.get("daily_token_budget").and_then(Value::as_u64) {
        patch.daily_token_budget = Some(tokens);
    }
    for (key, slot) in [
        ("quiet_start", &mut patch.quiet_start),
        ("quiet_end", &mut patch.quiet_end),
    ] {
        match body.get(key) {
            None => {}
            Some(Value::Null) => *slot = Some(None),
            Some(Value::String(s)) => *slot = Some(Some(s.clone())),
            Some(_) => {
                return Err(ApiError::bad_request(format!(
                    "{key} must be an \"HH:MM\" string or null"
                )))
            }
        }
    }
    gr::update_config(&bot_id, patch);
    Ok(Json(runner_view(&state, &bot_id)?))
}

/// `DELETE /api/bots/{id}/goal-runner/denied-payments/{record_id}`
/// — the owner clears ONE denied-payment record (scoped repeat
/// guard). `removed` says whether a record actually stood.
pub async fn delete_denied_payment(
    State(state): State<AppState>,
    Path((bot_id, record_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    if state.storage.get_bot(&bot_id).is_none() {
        return Err(ApiError::not_found(format!("bot not found: '{bot_id}'")));
    }
    let removed = gr::clear_denied_payment(&bot_id, &record_id);
    Ok(Json(json!({ "ok": true, "removed": removed })))
}

/// `POST /api/bots/{id}/goal-runner/clear-blocks` — the owner
/// clears the bot's SOFT repeat-guard blocks (challenge cap +
/// no-progress cap). Denied-payment records are untouched;
/// each is cleared on its own route above.
pub async fn post_clear_runner_blocks(
    State(state): State<AppState>,
    Path(bot_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if state.storage.get_bot(&bot_id).is_none() {
        return Err(ApiError::not_found(format!("bot not found: '{bot_id}'")));
    }
    gr::clear_soft_blocks(&bot_id);
    Ok(Json(json!({ "ok": true })))
}

/// `POST /api/goal-runner/runs/{id}/cancel` — 404 when the run is
/// unknown or no longer running.
pub async fn cancel_goal_run(
    State(_state): State<AppState>,
    Path(run_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if gr::cancel_run(&run_id) {
        Ok(Json(json!({ "ok": true, "cancelled": true })))
    } else {
        Err(ApiError::not_found(format!(
            "goal run not found or not running: '{run_id}'"
        )))
    }
}

/// How many shift reports the list route returns at most.
const SHIFT_REPORT_LIST_LIMIT: usize = 50;

/// `GET /api/bots/{id}/shift-reports` — the bot's durable shift
/// reports (one per closed Goal Runner / work-until-done run),
/// newest first.
pub async fn list_bot_shift_reports(
    State(state): State<AppState>,
    Path(bot_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if state.storage.get_bot(&bot_id).is_none() {
        return Err(ApiError::not_found(format!("bot not found: '{bot_id}'")));
    }
    let reports = crate::server::shift_reports::list_for_bot_at(
        &dias_home_dir(),
        &bot_id,
        SHIFT_REPORT_LIST_LIMIT,
    );
    Ok(Json(json!({ "ok": true, "reports": reports })))
}

/// `GET /api/bots/{id}/shift-reports/{report_id}` — one shift
/// report; 404 when it does not exist or belongs to another bot.
pub async fn get_bot_shift_report(
    State(state): State<AppState>,
    Path((bot_id, report_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    if state.storage.get_bot(&bot_id).is_none() {
        return Err(ApiError::not_found(format!("bot not found: '{bot_id}'")));
    }
    match crate::server::shift_reports::get_at(&dias_home_dir(), &bot_id, &report_id) {
        Some(report) => Ok(Json(json!({ "ok": true, "report": report }))),
        None => Err(ApiError::not_found(format!(
            "shift report not found: '{report_id}'"
        ))),
    }
}
