//! Approval-gate routes: the user reviews and decides pending
//! consequential tool calls (from the approval card in the chat).
//! The rule lists are fixed at the built-in defaults — there is no
//! rule-editing endpoint anymore.
//!
//! Backing store + gate logic: `crate::server::approvals`.

use axum::extract::State;
use axum::Json;
use serde_json::{json, Value};

use super::super::approvals::{decide, snapshot, DecideOutcome};
use super::super::state::AppState;
use super::super::{ApiError, JsonBody};

/// `GET /api/approvals` → `{enabled, allow_always, ask_first, pending, window_secs}`.
pub async fn list_approvals(State(_state): State<AppState>) -> Json<Value> {
    Json(snapshot())
}

/// `POST /api/approvals/decide` `{id, decision}` where decision is
/// `allow_once` | `deny` (`always` is accepted and grants once).
pub async fn decide_approval(
    State(_state): State<AppState>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    let id = body
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::bad_request("id is required"))?;
    let decision = body
        .get("decision")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::bad_request("decision is required"))?;
    if !matches!(decision, "allow_once" | "always" | "deny") {
        return Err(ApiError::bad_request(
            "decision must be allow_once, always or deny",
        ));
    }
    match decide(id, decision) {
        DecideOutcome::NotFound => Err(ApiError::not_found("approval request not found or expired")),
        outcome => Ok(Json(json!({
            "ok": true,
            "outcome": match outcome {
                DecideOutcome::GrantedOnce => "granted_once",
                DecideOutcome::Denied => "denied",
                DecideOutcome::NotFound => unreachable!(),
            },
        }))),
    }
}
