//! Admission decisions API (IDEA 2): the read model over
//! `$DIAS_HOME/admission-decisions.jsonl` for the desktop BotPanel
//! management list. Owner-facing desktop API (standard `/api` auth);
//! read-only — decisions are written by the intake paths, never here.

use axum::extract::Query;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use super::super::admission;
use super::super::state::dias_home_dir;

#[derive(Debug, Deserialize)]
pub struct DecisionsQuery {
    pub bot_id: Option<String>,
    pub limit: Option<usize>,
}

/// `GET /api/admission/decisions?bot_id=&limit=` → recent admission
/// decisions, newest first (default limit 50, max 200).
pub async fn list_decisions(Query(q): Query<DecisionsQuery>) -> Json<Value> {
    let limit = q.limit.unwrap_or(50).clamp(1, 200);
    let bot_id = q
        .bot_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let records = admission::recent_decisions_at(&dias_home_dir(), bot_id, limit);
    let views: Vec<Value> = records.iter().map(admission::record_view).collect();
    Json(json!({
        "decisions": views,
        "count": views.len(),
    }))
}
