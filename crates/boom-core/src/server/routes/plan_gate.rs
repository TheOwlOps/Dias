//! Plan-approval gate routes (P3): the per-bot toggle.
//!
//! - `GET /api/bots/{id}/plan-gate` → `{ok, enabled}` — the
//!   bot's opt-in state (default OFF).
//! - `PUT /api/bots/{id}/plan-gate` `{enabled}` — set it.
//!
//! Decisions on parked plans ride the existing approvals
//! endpoints (`GET /api/approvals` shows them with class
//! `plan_gate`; `POST /api/approvals/decide` resolves them) —
//! this route exists only for the switch itself, which lives in
//! the bot's panel next to the bot (not in Settings).

use axum::{
    extract::{Path, State},
    Json,
};
use serde_json::{json, Value};

use super::super::{plan_gate as pg, state::AppState, ApiError};

/// `GET /api/bots/{id}/plan-gate`
pub async fn get_bot_plan_gate(
    State(state): State<AppState>,
    Path(bot_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if state.storage.get_bot(&bot_id).is_none() {
        return Err(ApiError::not_found(format!("bot not found: '{bot_id}'")));
    }
    Ok(Json(json!({
        "ok": true,
        "enabled": pg::enabled_for(&bot_id),
    })))
}

/// `PUT /api/bots/{id}/plan-gate` `{enabled: bool}`
pub async fn put_bot_plan_gate(
    State(state): State<AppState>,
    Path(bot_id): Path<String>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    if state.storage.get_bot(&bot_id).is_none() {
        return Err(ApiError::not_found(format!("bot not found: '{bot_id}'")));
    }
    let enabled = body
        .get("enabled")
        .and_then(Value::as_bool)
        .ok_or_else(|| ApiError::bad_request("enabled (bool) is required"))?;
    pg::set_enabled(&bot_id, enabled).map_err(ApiError::bad_request)?;
    Ok(Json(json!({ "ok": true, "enabled": enabled })))
}
