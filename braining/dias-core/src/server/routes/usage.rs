//! Usage & cost routes: `GET /api/usage/summary`, `GET /api/usage/bot`.
//!
//! Costs come from live OpenRouter pricing (cached 24h). A model with no
//! known price reports token counts with `cost_usd: null` — never a guess.

use axum::{
    extract::{Query, State},
    Json,
};
use serde::Deserialize;
use serde_json::Value;

use super::super::state::AppState;
use super::super::{usage, ApiError};

#[derive(Debug, Deserialize)]
pub struct SummaryQuery {
    /// Only include the last N days. `0`/absent = all time.
    #[serde(default)]
    pub days: i64,
}

/// `GET /api/usage/summary?days=30` → `{by_provider, by_bot, total_*, pricing_as_of}`.
/// `by_bot` entries carry a resolved `bot_name` (null when the bot was
/// deleted after spending).
pub async fn get_summary(
    State(state): State<AppState>,
    Query(q): Query<SummaryQuery>,
) -> Result<Json<Value>, ApiError> {
    let days = q.days.max(0);
    let summary = usage::summarize(days).await;
    let mut value = serde_json::to_value(&summary).map_err(|e| {
        ApiError::new(
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed to serialize usage summary: {e}"),
        )
    })?;
    if let Some(by_bot) = value.get_mut("by_bot").and_then(Value::as_array_mut) {
        for entry in by_bot {
            let name = entry
                .get("bot_id")
                .and_then(Value::as_str)
                .and_then(|id| state.storage.get_bot(id))
                .map(|b| b.name);
            entry["bot_name"] = serde_json::to_value(name).unwrap_or(Value::Null);
        }
    }
    Ok(Json(value))
}

#[derive(Debug, Deserialize)]
pub struct BotUsageQuery {
    pub bot_id: String,
    /// `today` | `7d` | `30d`.
    #[serde(default = "default_usage_window")]
    pub window: String,
}

fn default_usage_window() -> String {
    "7d".to_string()
}

/// `GET /api/usage/bot?bot_id=..&window=7d` → one bot's usage detail
/// (totals, cache-read share, per-model rows) from the same ledger
/// aggregation the bot's own `my_usage` tool reads — the owner's
/// per-bot view and the bot's self-view can never drift apart.
/// Carries a resolved `bot_name` (null when the bot was deleted).
pub async fn get_bot_usage(
    State(state): State<AppState>,
    Query(q): Query<BotUsageQuery>,
) -> Result<Json<Value>, ApiError> {
    let detail = usage::bot_usage_detail(&q.bot_id, &q.window)
        .await
        .ok_or_else(|| {
            ApiError::new(
                axum::http::StatusCode::BAD_REQUEST,
                format!(
                    "unknown usage window {:?} (expected today | 7d | 30d)",
                    q.window
                ),
            )
        })?;
    let mut value = serde_json::to_value(&detail).map_err(|e| {
        ApiError::new(
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed to serialize bot usage: {e}"),
        )
    })?;
    let name = state.storage.get_bot(&q.bot_id).map(|b| b.name);
    value["bot_name"] = serde_json::to_value(name).unwrap_or(Value::Null);
    Ok(Json(value))
}

/// `GET /api/usage/plan` → `{plans: [PlanSnapshot + optional error]}`.
///
/// Real subscription-plan usage, from the providers themselves:
/// - codex-oauth / claude-oauth: the latest rate-limit snapshot
///   captured from actual response headers (empty until the account
///   has made a chat call — nothing is fabricated before then)
/// - gemini-oauth / antigravity: fetched live from Cloud Code's
///   retrieveUserQuota when connected; a fetch failure is reported
///   in `error` rather than silently dropping the provider.
pub async fn get_plan() -> Json<Value> {
    use crate::providers::{oauth, plan_usage};
    let mut plans: Vec<Value> = Vec::new();
    for snap in plan_usage::snapshots() {
        if let Ok(mut v) = serde_json::to_value(&snap) {
            v["error"] = Value::Null;
            plans.push(v);
        }
    }
    for id in ["gemini-oauth", "antigravity"] {
        let connected = if id == "antigravity" {
            crate::providers::antigravity::AntigravityTokens::load()
                .map(|t| t.is_connected())
                .unwrap_or(false)
        } else {
            oauth::OAuthTokens::load(id)
                .map(|t| t.is_connected())
                .unwrap_or(false)
        };
        if !connected {
            continue;
        }
        match plan_usage::fetch_cloud_quota(id).await {
            Ok(snap) => {
                if let Ok(mut v) = serde_json::to_value(&snap) {
                    v["error"] = Value::Null;
                    plans.push(v);
                }
            }
            Err(e) => plans.push(serde_json::json!({
                "provider_id": id,
                "source": "quota-api",
                "updated_at": 0,
                "windows": [],
                "models": [],
                "error": e.to_string(),
            })),
        }
    }
    // Attach the signed-in account email so the UI can show WHICH
    // account each plan belongs to (the address the provider has on
    // file — not a guess).
    let email_of = |id: &str| -> Option<String> {
        let email = if id == "antigravity" {
            crate::providers::antigravity::AntigravityTokens::load()
                .map(|t| t.email)
        } else {
            oauth::OAuthTokens::load(id).map(|t| t.email)
        };
        email.filter(|e| !e.trim().is_empty())
    };
    for plan in plans.iter_mut() {
        if let Some(id) = plan.get("provider_id").and_then(Value::as_str) {
            let id = id.to_string();
            plan["email"] = match email_of(&id) {
                Some(e) => Value::String(e),
                None => Value::Null,
            };
        }
    }
    Json(serde_json::json!({ "plans": plans }))
}
