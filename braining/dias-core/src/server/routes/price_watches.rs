//! Deal Watcher owner routes (see `tools::price_watch` for the
//! store and `server::price_watcher` for the background checker):
//!
//! - `GET /api/bots/{id}/price-watches` — the bot's watches (with
//!   last price + stock status + history), its price-drop alerts
//!   and its restock records. This is the owner-visible surface
//!   for alerts: a durable record the owner reads on an
//!   authenticated route, the Initiative / park-questions pattern.
//! - `POST /api/bots/{id}/price-watches/alerts/{alert_id}/seen` —
//!   mark one alert OR restock record seen (record ids are unique
//!   across the store). Recording only; it runs nothing.
//!
//! Both routes are scoped to the bot in the path: another bot's
//! watches and alerts are never served here, and marking an alert
//! that belongs to a different bot answers not-found.

use axum::{
    extract::{Path, State},
    Json,
};
use serde_json::{json, Value};

use super::super::{
    state::{dias_home_dir, AppState},
    ApiError,
};
use crate::tools::price_watch as pw;

/// `GET /api/bots/{id}/price-watches` →
/// `{ok, watches, alerts, restocks}`. Unknown bot → 404.
pub async fn get_bot_price_watches(
    State(state): State<AppState>,
    Path(bot_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if state.storage.get_bot(&bot_id).is_none() {
        return Err(ApiError::not_found(format!("bot not found: '{bot_id}'")));
    }
    let home = dias_home_dir();
    let watches = pw::list_watches_at(&home, &bot_id);
    let alerts = pw::list_alerts_at(&home, &bot_id);
    let restocks = pw::list_restocks_at(&home, &bot_id);
    Ok(Json(json!({
        "ok": true,
        "watches": watches.iter().map(pw::watch_json).collect::<Vec<_>>(),
        "alerts": alerts.iter().map(pw::alert_json).collect::<Vec<_>>(),
        "restocks": restocks.iter().map(pw::restock_json).collect::<Vec<_>>(),
    })))
}

/// `POST /api/bots/{id}/price-watches/alerts/{alert_id}/seen` →
/// `{ok, alert}` for a price alert, `{ok, restock}` for a restock
/// record (the same route serves both: record ids are unique
/// across the store). Unknown bot, unknown record, or a record
/// owned by a different bot → 404.
pub async fn mark_price_alert_seen(
    State(state): State<AppState>,
    Path((bot_id, alert_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    if state.storage.get_bot(&bot_id).is_none() {
        return Err(ApiError::not_found(format!("bot not found: '{bot_id}'")));
    }
    let home = dias_home_dir();
    let _marked = pw::mark_alert_seen_at(&home, &bot_id, &alert_id)
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
    if let Some(a) = pw::list_alerts_at(&home, &bot_id)
        .into_iter()
        .find(|a| a.id == alert_id)
    {
        return Ok(Json(json!({ "ok": true, "alert": pw::alert_json(&a) })));
    }
    if let Some(r) = pw::list_restocks_at(&home, &bot_id)
        .into_iter()
        .find(|r| r.id == alert_id)
    {
        return Ok(Json(json!({ "ok": true, "restock": pw::restock_json(&r) })));
    }
    Err(ApiError::not_found(format!(
        "price alert not found: '{alert_id}'"
    )))
}
