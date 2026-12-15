//! Combo routes: `GET /api/combos` and `PUT /api/combos`.
//!
//! A combo is a named fallback chain of `provider/model` members,
//! stored in `$DIAS_HOME/combos.json` (see
//! [`crate::proxy::combo`]). A combo is USED by naming it as the model
//! of a provider (Settings → Providers) or of a bot — the server then
//! builds a combo client whose every LLM call falls back across the
//! members (9Router mechanism).

use axum::Json;
use serde_json::{json, Value};

use super::super::{ApiError, JsonBody};
use crate::proxy::combo::{load_combo_defs, save_combo_defs, ComboDef};

/// `GET /api/combos` → `{combos: [{name, members: ["provider/model"], strategy}]}`.
pub async fn list_combos() -> Json<Value> {
    Json(json!({ "combos": load_combo_defs() }))
}

/// `PUT /api/combos` — replace the whole combo set.
/// Body: `{combos: [{name, members: ["provider/model", ...], strategy?}]}`.
/// Validates every definition (unique non-empty name, at least one
/// parseable member, known strategy) before saving anything.
pub async fn replace_combos(JsonBody(body): JsonBody) -> Result<Json<Value>, ApiError> {
    let raw = body
        .get("combos")
        .cloned()
        .ok_or_else(|| ApiError::bad_request("combos is required"))?;
    let defs: Vec<ComboDef> = serde_json::from_value(raw)
        .map_err(|e| ApiError::bad_request(format!("invalid combos: {e}")))?;
    let mut seen = std::collections::HashSet::new();
    for def in &defs {
        if def.name.trim().is_empty() {
            return Err(ApiError::bad_request("combo name must not be empty"));
        }
        if !seen.insert(def.name.clone()) {
            return Err(ApiError::bad_request(format!(
                "duplicate combo name: '{}'",
                def.name
            )));
        }
        let strategy = def.strategy.trim();
        if !strategy.is_empty() && !matches!(strategy, "fallback" | "round_robin" | "none") {
            return Err(ApiError::bad_request(format!(
                "combo '{}': unknown strategy '{strategy}'",
                def.name
            )));
        }
        if def.to_combo().is_none() {
            return Err(ApiError::bad_request(format!(
                "combo '{}': members must be non-empty 'provider/model' strings",
                def.name
            )));
        }
    }
    save_combo_defs(&defs)
        .map_err(|e| ApiError::new(axum::http::StatusCode::INTERNAL_SERVER_ERROR, format!("cannot save combos: {e}")))?;
    Ok(Json(json!({ "ok": true, "combos": defs })))
}
