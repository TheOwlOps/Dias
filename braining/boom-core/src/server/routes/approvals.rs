//! Approval-gate routes: the user reviews and decides pending
//! consequential tool calls (from the approval card in the chat).
//! The rule lists are fixed at the built-in defaults — there is no
//! rule-editing endpoint anymore.
//!
//! Backing store + gate logic: `crate::server::approvals`. Brokered
//! calls (permission broker, DESIGN §2) park here until decided;
//! `allow_remember` persists an exact grant for broker requests and
//! is rejected for consent-kind requests.
//!
//! Late decisions (Q11/Q18): a decide for an id whose park already
//! expired falls through to the settled ledger — inside the
//! 24 h late-decision window the decision is recorded on the
//! settled record and a continuation turn wakes the bot with the
//! verdict (`approval_followup`); past the window it is 410, and a
//! record that already carries a decision is 409.

use axum::extract::State;
use axum::http::StatusCode;
use axum::Json;
use serde_json::{json, Value};

use super::super::approval_followup;
use super::super::approvals::{
    answer_question, auto_review_snapshot, decide, decide_late, deny_question, revoke_grant,
    save_auto_review, snapshot, DecideOutcome, LateDecideOutcome,
};
use super::super::auto_review::AutoReviewConfig;
use super::super::state::AppState;
use super::super::{ApiError, JsonBody};

/// `GET /api/approvals` → `{enabled, allow_always, ask_first, pending, window_secs, grants, broker_timeout_secs}`.
pub async fn list_approvals(State(_state): State<AppState>) -> Json<Value> {
    Json(snapshot())
}

/// `POST /api/approvals/decide` `{id, decision}` where decision is
/// `allow_once` | `allow_remember` | `deny` (`always` is accepted
/// and grants once, for compatibility). Plan-approval pendings
/// (P3) accept the same verbs — `allow_once` approves, `deny`
/// declines — plus their own: `approve` | `edit` (with `steps`)
/// | `decline`.
pub async fn decide_approval(
    State(state): State<AppState>,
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
    if !matches!(
        decision,
        "allow_once" | "allow_remember" | "always" | "deny" | "approve" | "edit" | "decline"
    ) {
        return Err(ApiError::bad_request(
            "decision must be allow_once, allow_remember, always, deny, approve, edit or decline",
        ));
    }
    // Plan-gate pendings are not broker requests: route their
    // verbs (and the shared allow/deny verbs) to the plan gate
    // first when the id is one of its pendings.
    if crate::server::plan_gate::pending_views()
        .iter()
        .any(|p| p.id == id)
    {
        let edited_steps = body
            .get("steps")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect::<Vec<_>>()
            });
        if crate::server::plan_gate::decide_from_route(id, decision, edited_steps) {
            return Ok(Json(json!({
                "ok": true,
                "outcome": match decision {
                    "deny" | "decline" => "declined",
                    "edit" => "edited",
                    _ => "approved",
                },
            })));
        }
        return Err(ApiError::not_found(
            "plan approval request not found or expired",
        ));
    }
    match decide(id, decision) {
        DecideOutcome::NotFound => {
            // No live pending carries this id — but the settled
            // ledger may: an expired card can still be decided
            // late inside its window (Q11/Q18). The late decision
            // executes nothing; it is recorded on the settled
            // record and a continuation turn wakes the bot.
            match decide_late(id, decision) {
                LateDecideOutcome::LateDecided(rec) => {
                    let outcome = if rec.late_decision.as_deref() == Some("allow") {
                        "late_granted"
                    } else {
                        "late_denied"
                    };
                    approval_followup::spawn_late_continuation(state.clone(), rec);
                    Ok(Json(json!({
                        "ok": true,
                        "outcome": outcome,
                        "continuation": "queued",
                    })))
                }
                LateDecideOutcome::AlreadyDecided => Err(ApiError::new(
                    StatusCode::CONFLICT,
                    "this approval was already decided",
                )
                .with_code("approval_already_decided")),
                LateDecideOutcome::TooLate => Err(ApiError::new(
                    StatusCode::GONE,
                    "approval expired beyond the late-decision window",
                )
                .with_code("approval_too_late")),
                LateDecideOutcome::NotFound => {
                    Err(ApiError::not_found("approval request not found or expired"))
                }
            }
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

/// `POST /api/approvals/answer` `{id, input_responses}` — answer a
/// parked owner question (MRTR); `{id, deny: true}` declines it,
/// which fails the waiting call (denying a question approves
/// nothing). 404 when the question is unknown or already resolved.
pub async fn answer_approval_question(
    State(_state): State<AppState>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    let id = body
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::bad_request("id is required"))?;
    let resolved = if body.get("deny").and_then(Value::as_bool) == Some(true) {
        deny_question(id)
    } else {
        let responses = body
            .get("input_responses")
            .cloned()
            .ok_or_else(|| ApiError::bad_request("input_responses is required"))?;
        answer_question(id, responses)
    };
    if resolved {
        Ok(Json(json!({ "ok": true })))
    } else {
        Err(ApiError::not_found(
            "question not found, expired, or already answered",
        ))
    }
}

/// `GET /api/approvals/auto-review` → stored config + effective provider/model.
pub async fn get_auto_review(State(_state): State<AppState>) -> Json<Value> {
    Json(auto_review_snapshot())
}

/// `PUT /api/approvals/auto-review` → validate + persist + return stored.
/// Validation errors are 400 and leave the stored config unchanged.
pub async fn put_auto_review(
    State(_state): State<AppState>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    // Rebuild a config from the JSON body via serde so unknown/missing
    // fields get the documented defaults; a malformed shape is a 400.
    let cfg: AutoReviewConfig = serde_json::from_value(Value::Object(body.clone()))
        .map_err(|e| ApiError::bad_request(format!("invalid auto-review config: {e}")))?;
    match save_auto_review(cfg) {
        Ok(v) => Ok(Json(v)),
        Err(e) => Err(ApiError::bad_request(e)),
    }
}
