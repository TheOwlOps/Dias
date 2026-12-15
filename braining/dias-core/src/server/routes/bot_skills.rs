//! Per-bot custom skill routes (the "add a skill from anywhere"
//! flow). All state lives in `tools::bot_skills`; these handlers
//! only adapt HTTP shapes.
//!
//! - `GET    /api/bots/{id}/custom-skills`
//! - `POST   /api/bots/{id}/custom-skills/preview`
//!     body: `{url}` | `{text}` | `{local_path}` |
//!           `{files: [{path, content}]}` (+ optional `folder`)
//! - `POST   /api/bots/{id}/custom-skills/install`
//!     body: `{preview_id, name}`
//! - `POST   /api/bots/{id}/custom-skills/install-oneclick`
//!     body: `{url}` — stage + install + enable every passing
//!     candidate in one step
//! - `POST   /api/bots/{id}/custom-skills/{name}/enabled`
//!     body: `{enabled: bool}`
//! - `DELETE /api/bots/{id}/custom-skills/{name}`

use axum::extract::{Path, State};
use axum::Json;
use serde_json::Value;

use super::super::{ApiError, AppState, JsonBody};
use crate::tools::bot_skills::{
    bundle_from_text, bundles_from_file_set, bundles_from_local_path, fetch_bundles,
    install_staged, list_custom_skills, parse_skill_source, remove_custom_skill,
    set_custom_skill_enabled, source_label, stage_preview, BundleFile, MAX_CANDIDATES,
};

fn require_bot(state: &AppState, id: &str) -> Result<(), ApiError> {
    if state.storage.get_bot(id).is_none() {
        return Err(ApiError::not_found(format!("unknown bot: {id}")));
    }
    Ok(())
}

/// Same ToolError → ApiError mapping as the global skill routes
/// (`misc::skill_tool_error`): bad input 400, missing 404,
/// blocked 403, anything else 500.
fn tool_error(e: crate::tools::ToolError) -> ApiError {
    use crate::tools::ToolError as TE;
    match e {
        TE::InvalidArgs(msg) => ApiError::bad_request(msg),
        TE::NotFound(msg) => ApiError::not_found(msg),
        TE::Blocked(msg) => ApiError::new(
            axum::http::StatusCode::FORBIDDEN,
            format!("blocked: {msg}"),
        ),
        other => ApiError::new(
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            other.to_string(),
        ),
    }
}

pub async fn list_bot_custom_skills(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require_bot(&state, &id)?;
    let skills: Vec<Value> = list_custom_skills(&id)
        .into_iter()
        .map(|s| serde_json::to_value(&s).unwrap_or(Value::Null))
        .collect();
    Ok(Json(serde_json::json!({
        "bot_id": id,
        "count": skills.len(),
        "skills": skills,
    })))
}

pub async fn preview_bot_custom_skill(
    State(state): State<AppState>,
    Path(id): Path<String>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    require_bot(&state, &id)?;
    let (bundles, source_label) = if let Some(url) = body.get("url").and_then(Value::as_str) {
        let source = parse_skill_source(url).map_err(ApiError::bad_request)?;
        let label = source_label(&source);
        let bundles = fetch_bundles(&source)
            .await
            .map_err(ApiError::bad_request)?;
        (bundles, label)
    } else if let Some(text) = body.get("text").and_then(Value::as_str) {
        // Pasted text has no folder; the frontmatter name stands in
        // for it (see bundle_from_text), so no name/folder check
        // applies — exactly like a skill at a repository root.
        (vec![bundle_from_text(text)], "pasted text".to_string())
    } else if let Some(files) = body.get("files").and_then(Value::as_array) {
        let mut set: Vec<BundleFile> = Vec::new();
        for f in files {
            let path = f
                .get("path")
                .and_then(Value::as_str)
                .ok_or_else(|| ApiError::bad_request("each file needs a path"))?;
            let content = f
                .get("content")
                .and_then(Value::as_str)
                .ok_or_else(|| ApiError::bad_request("each file needs text content"))?;
            set.push(BundleFile {
                path: path.to_string(),
                content: content.as_bytes().to_vec(),
            });
        }
        let folder = body
            .get("folder")
            .and_then(Value::as_str)
            .map(str::to_string);
        (
            bundles_from_file_set(set, folder),
            "local files".to_string(),
        )
    } else if let Some(local_path) = body.get("local_path").and_then(Value::as_str) {
        let bundles = bundles_from_local_path(std::path::Path::new(local_path))
            .map_err(ApiError::bad_request)?;
        (bundles, format!("local path {local_path}"))
    } else {
        return Err(ApiError::bad_request(
            "preview needs one of: url, text, files, local_path",
        ));
    };
    if bundles.is_empty() {
        return Err(ApiError::bad_request(
            "no SKILL.md found in that input — a skill is a folder containing SKILL.md",
        ));
    }
    if bundles.len() > MAX_CANDIDATES {
        return Err(ApiError::bad_request(format!(
            "that source holds {} skills — the per-import cap is {MAX_CANDIDATES}; link a subfolder instead",
            bundles.len()
        )));
    }
    let shield = crate::security::secret_shield::shield();
    let outcome = stage_preview(&id, bundles, &source_label, &shield);
    serde_json::to_value(&outcome)
        .map(Json)
        .map_err(|e| ApiError::bad_request(format!("preview encode: {e}")))
}

pub async fn install_bot_custom_skill(
    State(state): State<AppState>,
    Path(id): Path<String>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    require_bot(&state, &id)?;
    let preview_id = body
        .get("preview_id")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::bad_request("preview_id is required"))?;
    let name = body
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::bad_request("name is required"))?;
    let meta = install_staged(&id, preview_id, name).map_err(tool_error)?;
    Ok(Json(serde_json::to_value(&meta).unwrap_or(Value::Null)))
}

/// `POST /api/bots/{id}/custom-skills/install-oneclick` — body
/// `{url}` → `{installed: [name], rejected: [{name?, reason}]}`.
/// Runs the exact staged pipeline (fetch → validate → shield
/// scan → stage) and then installs AND enables every candidate
/// that passed. Nothing is loosened: a shield-blocked or invalid
/// candidate comes back in `rejected`, never installed.
pub async fn install_bot_custom_skill_oneclick(
    State(state): State<AppState>,
    Path(id): Path<String>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    require_bot(&state, &id)?;
    let url = body
        .get("url")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::bad_request("url is required"))?;
    let source = parse_skill_source(url).map_err(ApiError::bad_request)?;
    let label = source_label(&source);
    let bundles = fetch_bundles(&source).await.map_err(ApiError::bad_request)?;
    if bundles.is_empty() {
        return Err(ApiError::bad_request(
            "no SKILL.md found in that input — a skill is a folder containing SKILL.md",
        ));
    }
    if bundles.len() > MAX_CANDIDATES {
        return Err(ApiError::bad_request(format!(
            "that source holds {} skills — the per-import cap is {MAX_CANDIDATES}; link a subfolder instead",
            bundles.len()
        )));
    }
    let shield = crate::security::secret_shield::shield();
    let outcome = stage_preview(&id, bundles, &label, &shield);
    let mut installed: Vec<Value> = Vec::new();
    let mut rejected: Vec<Value> = outcome
        .rejected
        .iter()
        .map(|r| {
            serde_json::json!({
                "name": r.name,
                "reason": r.errors.join("; "),
                "errors": r.errors,
            })
        })
        .collect();
    if let Some(preview_id) = &outcome.preview_id {
        for cand in &outcome.candidates {
            match install_staged(&id, preview_id, &cand.name)
                .and_then(|_| set_custom_skill_enabled(&id, &cand.name, true))
            {
                Ok(_) => installed.push(serde_json::json!(cand.name)),
                Err(e) => rejected.push(serde_json::json!({
                    "name": cand.name,
                    "reason": e.to_string(),
                })),
            }
        }
    }
    Ok(Json(serde_json::json!({
        "installed": installed,
        "rejected": rejected,
    })))
}

pub async fn set_bot_custom_skill_enabled(
    State(state): State<AppState>,
    Path((id, name)): Path<(String, String)>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    require_bot(&state, &id)?;
    let enabled = body
        .get("enabled")
        .and_then(Value::as_bool)
        .ok_or_else(|| ApiError::bad_request("enabled (bool) is required"))?;
    let meta = set_custom_skill_enabled(&id, &name, enabled).map_err(tool_error)?;
    Ok(Json(serde_json::to_value(&meta).unwrap_or(Value::Null)))
}

pub async fn remove_bot_custom_skill(
    State(state): State<AppState>,
    Path((id, name)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    require_bot(&state, &id)?;
    remove_custom_skill(&id, &name).map_err(tool_error)?;
    Ok(Json(serde_json::json!({ "removed": name })))
}
