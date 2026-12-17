//! Proactive Messages owner routes (see `server::proactive` for
//! the policy module):
//!
//! - `GET /api/bots/{id}/proactive-messages` — the bot's ledger,
//!   newest first: what the bot proactively sent the owner, what
//!   is deferred to quiet-end, and what was dropped on
//!   revalidation. Read-only; it sends nothing.
//! - `GET|PUT /api/settings/proactive` (routes::misc) — the
//!   global default + daily cap.
//! - The per-bot override rides the bot record's
//!   `proactive_enabled` field through the ordinary
//!   `PUT /api/bots/{id}` patch — the exact mechanism the desktop
//!   uses for the Initiative override
//!   (`setBotInitiativeOverride` → `PUT /api/bots/{id}` with only
//!   `{initiative_enabled}`), so no dedicated override route
//!   exists.

use axum::{
    extract::{Path, State},
    Json,
};
use serde_json::{json, Value};

use super::super::{
    proactive as pro,
    state::{dias_home_dir, AppState},
    ApiError,
};

/// `GET /api/bots/{id}/proactive-messages` →
/// `{ok: true, messages: [...]}` newest first, at most 100.
/// Unknown bot → 404, like every other per-bot owner route.
pub async fn list_bot_proactive_messages(
    State(state): State<AppState>,
    Path(bot_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if state.storage.get_bot(&bot_id).is_none() {
        return Err(ApiError::not_found(format!("bot not found: '{bot_id}'")));
    }
    let home = dias_home_dir();
    let messages = pro::list_for_bot_at(&home, &bot_id, 100);
    Ok(Json(json!({
        "ok": true,
        "messages": messages.iter().map(|m| m.view()).collect::<Vec<_>>(),
    })))
}
