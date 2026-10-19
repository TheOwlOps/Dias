//! Usage & cost routes: `GET /api/usage/summary`.
//!
//! Costs come from live OpenRouter pricing (cached 24h). A model with no
//! known price reports token counts with `cost_usd: null` — never a guess.

use axum::{extract::Query, Json};
use serde::Deserialize;
use serde_json::Value;

use super::super::{usage, ApiError};

#[derive(Debug, Deserialize)]
pub struct SummaryQuery {
    /// Only include the last N days. `0`/absent = all time.
    #[serde(default)]
    pub days: i64,
}

/// `GET /api/usage/summary?days=30` → `{by_provider, total_*, pricing_as_of}`.
pub async fn get_summary(
    Query(q): Query<SummaryQuery>,
) -> Result<Json<Value>, ApiError> {
    let days = q.days.max(0);
    let summary = usage::summarize(days).await;
    serde_json::to_value(&summary).map(Json).map_err(|e| {
        ApiError::new(
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed to serialize usage summary: {e}"),
        )
    })
}
