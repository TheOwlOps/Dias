//! External-agent book routes (owner-only API, crate `dias_agents`):
//! - `GET    /api/agents`          — list the agent book
//! - `GET    /api/agents/presets`  — built-in presets the owner can add in one step
//! - `POST   /api/agents`          — create (a full draft, or `{preset: "<key>"}`)
//! - `PUT    /api/agents/{id}`     — update from a partial draft
//! - `DELETE /api/agents/{id}`     — delete
//!
//! The book itself lives in crate `dias_agents` behind its
//! `BookStore` seam; these handlers are only the HTTP layer over it,
//! mirroring `routes/ssh.rs`. Agent records never contain secrets.
//!
//! Deleting an agent does NOT rewrite any bot's
//! `external_agent_ids`: an orphaned id simply stops resolving, and
//! `dias_agents::authorize` refuses it cleanly on the next
//! `agent_run` — the same stance the SSH routes take when a host is
//! deleted out from under a bot's `ssh_host_ids`.

use axum::extract::{Path, State};
use axum::Json;
use serde_json::{json, Value};

use super::super::{state::AppState, ApiError, JsonBody};

fn store() -> dias_agents::JsonFileStore {
    crate::tools::agent_run::agent_book_store()
}

fn agent_api_err(e: dias_agents::AgentError) -> ApiError {
    // Mirrors `ssh_api_err`: lookup problems are 404s, everything
    // else is a 400; the machine kind rides along as the error
    // `code` so the desktop can localize without matching text.
    let status = match e.kind {
        dias_agents::AgentErrorKind::NotFound => axum::http::StatusCode::NOT_FOUND,
        _ => axum::http::StatusCode::BAD_REQUEST,
    };
    ApiError::new(status, e.detail.clone()).with_code(e.kind_str())
}

/// Parse the draft-relevant fields of a create/update body. `create`
/// requires the identity fields (the crate validates them); updates
/// take whatever is present.
fn parse_draft(
    body: &serde_json::Map<String, Value>,
    create: bool,
) -> Result<dias_agents::AgentDraft, ApiError> {
    let get_str = |key: &str| body.get(key).and_then(Value::as_str).map(str::to_string);
    let mut draft = dias_agents::AgentDraft::default();
    if create || body.contains_key("label") {
        draft.label = get_str("label");
    }
    if create || body.contains_key("command") {
        draft.command = get_str("command");
    }
    if body.contains_key("args") {
        let args = body
            .get("args")
            .and_then(Value::as_array)
            .ok_or_else(|| ApiError::bad_request("args must be an array of strings"))?;
        let mut parsed = Vec::with_capacity(args.len());
        for arg in args {
            parsed.push(
                arg.as_str()
                    .ok_or_else(|| ApiError::bad_request("args must be an array of strings"))?
                    .to_string(),
            );
        }
        draft.args = Some(parsed);
    }
    if body.contains_key("prompt_delivery") {
        draft.prompt_delivery = match get_str("prompt_delivery").as_deref() {
            Some(raw) => Some(dias_agents::PromptDelivery::parse(raw).ok_or_else(|| {
                ApiError::bad_request(format!(
                    "prompt_delivery must be arg or stdin (got '{raw}')"
                ))
            })?),
            None => None,
        };
    }
    if body.contains_key("parser") {
        draft.parser = match get_str("parser").as_deref() {
            Some(raw) => Some(dias_agents::OutputParser::parse(raw).ok_or_else(|| {
                ApiError::bad_request(format!(
                    "parser must be stream_json or text (got '{raw}')"
                ))
            })?),
            None => None,
        };
    }
    if body.contains_key("default_timeout_secs") {
        draft.default_timeout_secs = body.get("default_timeout_secs").and_then(Value::as_u64);
    }
    if body.contains_key("max_timeout_secs") {
        draft.max_timeout_secs = body.get("max_timeout_secs").and_then(Value::as_u64);
    }
    if body.contains_key("enabled") {
        draft.enabled = body.get("enabled").and_then(Value::as_bool);
    }
    if body.contains_key("note") {
        draft.note = Some(match body.get("note") {
            Some(Value::Null) => None,
            Some(v) => v.as_str().map(str::to_string),
            None => None,
        });
    }
    Ok(draft)
}

pub async fn list_agents(State(_state): State<AppState>) -> Result<Json<Value>, ApiError> {
    let store = store();
    let agents = dias_agents::load_agents(&store);
    Ok(Json(json!({ "agents": agents })))
}

pub async fn list_presets(State(_state): State<AppState>) -> Result<Json<Value>, ApiError> {
    let presets: Vec<Value> = dias_agents::presets()
        .iter()
        .map(|p| json!({ "key": p.key, "label": p.label, "description": p.description }))
        .collect();
    Ok(Json(json!({ "presets": presets })))
}

pub async fn create_agent_route(
    State(_state): State<AppState>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    let store = store();
    // One-step create from a built-in preset: `{preset: "<key>"}`.
    if let Some(key) = body
        .get("preset")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        let preset = dias_agents::preset_agent(key).ok_or_else(|| {
            agent_api_err(dias_agents::AgentError::new(
                dias_agents::AgentErrorKind::Invalid,
                format!("unknown agent preset '{key}'"),
            ))
        })?;
        let draft = dias_agents::AgentDraft {
            label: Some(preset.label),
            command: Some(preset.command),
            args: Some(preset.args),
            prompt_delivery: Some(preset.prompt_delivery),
            parser: Some(preset.parser),
            default_timeout_secs: Some(preset.default_timeout_secs),
            max_timeout_secs: Some(preset.max_timeout_secs),
            enabled: Some(preset.enabled),
            note: Some(preset.note),
        };
        let agent = dias_agents::create_agent(&store, &draft).map_err(agent_api_err)?;
        return Ok(Json(json!({ "agent": agent })));
    }
    let draft = parse_draft(&body, true)?;
    let agent = dias_agents::create_agent(&store, &draft).map_err(agent_api_err)?;
    Ok(Json(json!({ "agent": agent })))
}

pub async fn update_agent_route(
    State(_state): State<AppState>,
    Path(id): Path<String>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    let store = store();
    let draft = parse_draft(&body, false)?;
    let agent = dias_agents::update_agent(&store, &id, &draft).map_err(agent_api_err)?;
    Ok(Json(json!({ "agent": agent })))
}

pub async fn delete_agent_route(
    State(_state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let store = store();
    // Orphaned ids left in bots' `external_agent_ids` are refused
    // cleanly by `authorize` — see the module docs; the bot lists
    // are deliberately not rewritten here.
    let removed = dias_agents::delete_agent(&store, &id).map_err(agent_api_err)?;
    Ok(Json(json!({ "deleted": removed.id })))
}
