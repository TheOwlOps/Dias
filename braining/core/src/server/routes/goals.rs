//! Goal panel routes (P6): the owner's view + controls for one
//! bot's durable goal, next to the bot (BotPanel) — not Settings.
//!
//! - `GET /api/bots/{id}/goal` — the live goal (active or
//!   paused) with steps/evidence/notes, or `goal: null`.
//! - `PUT /api/bots/{id}/goal/notes` `{notes: [..]}` — replace
//!   the goal's notes with the edited list.
//! - `POST /api/bots/{id}/goal/pause` `{paused: bool}` — pause
//!   (goal leaves the prompt block + the Goal Runner's sights,
//!   nothing deleted) or resume.
//! - `DELETE /api/bots/{id}/goal` — drop the goal (terminal
//!   `dropped` status; the record stays in history).
//!
//! The Goal Runner controls live at `/api/bots/{id}/goal-runner`
//! (P1) and the plan-gate switch at `/api/bots/{id}/plan-gate`
//! (P3); the panel composes all of them.

use axum::{
    extract::{Path, State},
    Json,
};
use serde_json::{json, Value};

use super::super::{
    state::{dias_home_dir, AppState},
    ApiError,
};
use crate::tools::goals as g;

fn goals_file() -> std::path::PathBuf {
    dias_home_dir().join("goals.json")
}

fn live_goal_view(bot_id: &str) -> Value {
    match g::live_goal_at(&goals_file(), bot_id) {
        Some(goal) => g::goal_json(&goal),
        None => Value::Null,
    }
}

fn require_bot(state: &AppState, bot_id: &str) -> Result<(), ApiError> {
    if state.storage.get_bot(bot_id).is_none() {
        return Err(ApiError::not_found(format!("bot not found: '{bot_id}'")));
    }
    Ok(())
}

/// `GET /api/bots/{id}/goal`
pub async fn get_bot_goal(
    State(state): State<AppState>,
    Path(bot_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require_bot(&state, &bot_id)?;
    Ok(Json(json!({
        "ok": true,
        "goal": live_goal_view(&bot_id),
    })))
}

/// `PUT /api/bots/{id}/goal/notes` `{notes: [string]}`
pub async fn put_bot_goal_notes(
    State(state): State<AppState>,
    Path(bot_id): Path<String>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    require_bot(&state, &bot_id)?;
    let notes: Vec<String> = body
        .get("notes")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .ok_or_else(|| ApiError::bad_request("notes (array of strings) is required"))?;
    g::set_goal_notes_at(&goals_file(), &bot_id, &notes)
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
    Ok(Json(json!({
        "ok": true,
        "goal": live_goal_view(&bot_id),
    })))
}

/// `POST /api/bots/{id}/goal/pause` `{paused: bool}`
pub async fn post_bot_goal_pause(
    State(state): State<AppState>,
    Path(bot_id): Path<String>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    require_bot(&state, &bot_id)?;
    let paused = body
        .get("paused")
        .and_then(Value::as_bool)
        .ok_or_else(|| ApiError::bad_request("paused (bool) is required"))?;
    g::set_goal_paused_at(&goals_file(), &bot_id, paused)
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
    Ok(Json(json!({
        "ok": true,
        "goal": live_goal_view(&bot_id),
    })))
}

/// `DELETE /api/bots/{id}/goal`
pub async fn delete_bot_goal(
    State(state): State<AppState>,
    Path(bot_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require_bot(&state, &bot_id)?;
    let dropped = g::drop_goal_at(&goals_file(), &bot_id)
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
    Ok(Json(json!({
        "ok": true,
        "goal": g::goal_json(&dropped),
    })))
}
