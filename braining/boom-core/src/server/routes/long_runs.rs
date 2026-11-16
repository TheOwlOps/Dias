//! Work-until-done routes (P2):
//!
//! - `POST /api/bots/{id}/long-runs` — start a long-budget run
//!   for one user-assigned task. Body: `{task, budget_mins?,
//!   session_id?}`; the budget clamps to the supported 60–120
//!   minute band (default 90). The session defaults to the bot's
//!   DM session, where its PlanCard and history live.
//! - `GET /api/bots/{id}/long-runs` — the bot's runs, newest
//!   first, with their end-of-run reports.
//! - `POST /api/long-runs/{id}/stop` — stop a running run through
//!   the existing turn-cancellation path.

use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use serde_json::{json, Value};

use super::super::{
    long_runs as lr,
    state::AppState,
    ApiError,
};

/// `POST /api/bots/{id}/long-runs`
pub async fn start_bot_long_run(
    State(state): State<AppState>,
    Path(bot_id): Path<String>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let Some(bot) = state.storage.get_bot(&bot_id) else {
        return Err(ApiError::not_found(format!("bot not found: '{bot_id}'")));
    };
    let task = body
        .get("task")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| ApiError::bad_request("task is required"))?;
    let budget_mins = body
        .get("budget_mins")
        .and_then(Value::as_u64)
        .map(|m| lr::clamp_budget_mins(m.min(u32::MAX as u64) as u32))
        .unwrap_or(lr::DEFAULT_BUDGET_MINS);
    let session_id = body
        .get("session_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("botmsg_{bot_id}"));
    // One long run per bot (the per-bot turn lock would refuse a
    // second anyway — refuse HERE, with a sentence, instead of
    // journaling an instant failure).
    if let Some(running) = lr::load_store().running_for_bot(&bot_id) {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            format!(
                "bot already has a work-until-done run in progress ({})",
                running.id
            ),
        ));
    }
    if state
        .turn
        .is_running(&crate::server::state::bot_turn_key(&bot_id))
    {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "bot already has a turn running — wait for it to finish first",
        ));
    }
    if !state.harness.is_configured() {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "no LLM provider is configured",
        ));
    }
    let run = lr::start_long_run(&state, &bot, task, budget_mins, &session_id);
    Ok(Json(json!({ "ok": true, "run": run })))
}

/// `GET /api/bots/{id}/long-runs`
pub async fn list_bot_long_runs(
    State(state): State<AppState>,
    Path(bot_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if state.storage.get_bot(&bot_id).is_none() {
        return Err(ApiError::not_found(format!("bot not found: '{bot_id}'")));
    }
    let runs = lr::list_runs_for_bot(&bot_id);
    Ok(Json(json!({ "ok": true, "runs": runs, "count": runs.len() })))
}

/// `POST /api/long-runs/{id}/stop` — 404 when the run is unknown
/// or already finished.
pub async fn stop_long_run(
    State(_state): State<AppState>,
    Path(run_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if lr::stop_run(&run_id) {
        Ok(Json(json!({ "ok": true, "stopped": true })))
    } else {
        Err(ApiError::not_found(format!(
            "long run not found or not running: '{run_id}'"
        )))
    }
}
