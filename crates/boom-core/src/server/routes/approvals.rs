//! Approval-gate routes: the user reviews and decides pending
//! consequential tool calls (from the approval card in the chat).
//! The rule lists are fixed at the built-in defaults — there is no
//! rule-editing endpoint anymore.
//!
//! Backing store + gate logic: `crate::server::approvals`. Brokered
//! calls (permission broker, DESIGN §2) park here until decided;
//! `allow_remember` persists an exact grant for broker requests and
//! is rejected for consent-kind requests.

use axum::extract::State;
use axum::Json;
use serde_json::{json, Value};

use super::super::approvals::{decide, revoke_grant, snapshot, DecideOutcome};
use super::super::state::AppState;
use super::super::{ApiError, JsonBody};

/// `GET /api/approvals` → `{enabled, allow_always, ask_first, pending, window_secs, grants, broker_timeout_secs}`.
pub async fn list_approvals(State(_state): State<AppState>) -> Json<Value> {
    Json(snapshot())
}

/// `POST /api/approvals/decide` `{id, decision}` where decision is
/// `allow_once` | `allow_remember` | `deny` (`always` is accepted
/// and grants once, for compatibility).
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
    if !matches!(decision, "allow_once" | "allow_remember" | "always" | "deny") {
        return Err(ApiError::bad_request(
            "decision must be allow_once, allow_remember, always or deny",
        ));
    }
    match decide(id, decision) {
        DecideOutcome::NotFound => {
            Err(ApiError::not_found("approval request not found or expired"))
        }
        DecideOutcome::RememberNotAllowed => Err(ApiError::bad_request(
            "allow_remember is not available for consent requests",
        )),
        outcome => Ok(Json(json!({
            "ok": true,
            "outcome": match outcome {
                DecideOutcome::GrantedOnce => "granted_once",
                DecideOutcome::GrantedRemembered => "granted_remembered",
                DecideOutcome::Denied => "denied",
                DecideOutcome::NotFound | DecideOutcome::RememberNotAllowed => unreachable!(),
            },
        }))),
    }
}

/// `POST /api/approvals/revoke` `{grant_id}` — remove one persisted
/// exact grant (additive route, DESIGN §4).
pub async fn revoke_approval(
    State(_state): State<AppState>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    let grant_id = body
        .get("grant_id")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::bad_request("grant_id is required"))?;
    if revoke_grant(grant_id) {
        Ok(Json(json!({ "ok": true })))
    } else {
        Err(ApiError::not_found("grant not found"))
    }
}
