//! Approval-gate routes: the user reviews pending consequential tool
//! calls and edits the Ask-first / Allow-always rule lists.
//!
//! Backing store + gate logic: `crate::server::approvals`.

use axum::extract::State;
use axum::Json;
use serde_json::{json, Value};

use super::super::approvals::{decide, save_rules, snapshot, ApprovalRules, DecideOutcome};
use super::super::state::AppState;
use super::super::{ApiError, JsonBody};

/// `GET /api/approvals` → `{enabled, allow_always, ask_first, pending, window_secs}`.
pub async fn list_approvals(State(_state): State<AppState>) -> Json<Value> {
    Json(snapshot())
}

/// `POST /api/approvals/decide` `{id, decision}` where decision is
/// `allow_once` | `always` | `deny`.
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
                DecideOutcome::GrantedAlways => "granted_always",
                DecideOutcome::Denied => "denied",
                DecideOutcome::NotFound => unreachable!(),
            },
        }))),
    }
}

/// `PUT /api/approvals/rules` — full replace of the rule lists.
pub async fn replace_rules(
    State(_state): State<AppState>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    let strings = |key: &str| -> Vec<String> {
        body.get(key)
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default()
    };
    let rules = ApprovalRules {
        enabled: body.get("enabled").and_then(Value::as_bool).unwrap_or(true),
        allow_always: strings("allow_always"),
        ask_first: strings("ask_first"),
    };
    save_rules(&rules).map_err(|e| {
        ApiError::new(
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            format!("cannot save rules: {e}"),
        )
    })?;
    Ok(Json(json!({ "ok": true })))
}
