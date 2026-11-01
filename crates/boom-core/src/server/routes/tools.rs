//! `GET /api/tools` and `POST /api/tools/run`.

use std::sync::atomic::{AtomicU64, Ordering};

use axum::{extract::State, http::StatusCode, Json};
use serde_json::{json, Value};

use super::super::{
    approvals::{global_broker, TurnIdentity},
    state::AppState,
    ApiError, JsonBody,
};

/// Per-request key for the synthetic broker identity below (the
/// consent set and audit rows key on it; uniqueness keeps concurrent
/// trial-runs from sharing consent state).
static API_RUN_SEQ: AtomicU64 = AtomicU64::new(1);

/// `GET /api/tools` → `{tools: [{name, description, group}], count}`.
pub async fn list_tools(State(state): State<AppState>) -> Json<Value> {
    let tools: Vec<Value> = state
        .tools
        .list_tools()
        .into_iter()
        .map(|t| {
            json!({
                "name": t.name,
                "description": t.description,
                "group": if t.group.is_empty() { "other".to_string() } else { t.group },
            })
        })
        .collect();
    Json(json!({ "tools": tools, "count": tools.len() }))
}

/// `POST /api/tools/run` — body `{tool, args?}`.
///
/// Field aliases (frontend ↔ backend compatibility):
/// - tool name: `tool` (canonical) or `name` — `tool` wins when both present.
/// - arguments: `args`, `arguments`, `input`, `parameters` — first present wins.
///
/// Contract (mirrors `_handle_tool_run`):
/// - tool name missing/blank → 400 `"tool is required"`
/// - args present but not an object → 400 `"args must be an object"`
/// - unknown tool → 404 `"tool not found: {name}"`
/// - tool disabled via marketplace → 403 `"tool is disabled: {name}"`
/// - success → 200 `{ok: true, result}` (result truncated to 2000 chars)
/// - tool failure → 200 `{ok: false, error}` (truncated to 500 chars)
pub async fn run_tool(
    State(state): State<AppState>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    fn non_empty_str(v: Option<&Value>) -> Option<&str> {
        v.and_then(Value::as_str).filter(|s| !s.is_empty())
    }
    let tool_name = match non_empty_str(body.get("tool"))
        .or_else(|| non_empty_str(body.get("name")))
    {
        Some(n) => n.to_string(),
        None => return Err(ApiError::bad_request("tool is required")),
    };
    let args = ["args", "arguments", "input", "parameters"]
        .iter()
        .find_map(|k| body.get(*k));
    let args = match args {
        None | Some(Value::Null) => serde_json::Map::new(),
        Some(Value::Object(map)) => map.clone(),
        Some(_) => return Err(ApiError::bad_request("args must be an object")),
    };

    if !state.tools.list_tools().iter().any(|t| t.name == tool_name) {
        return Err(ApiError::not_found(format!("tool not found: {tool_name}")));
    }

    // Disabled tools (via marketplace) must not run, even through this raw API.
    if state.storage.disabled_tools().contains(&tool_name) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            format!("tool is disabled: {tool_name}"),
        ));
    }

    // Secret-egress GĐ0 (audit E13): this route used to execute ANY
    // tool with no broker evaluation and no turn context — reachable
    // from a bot's own shell via a loopback `curl` (the auth layer now
    // requires a token or a trusted Origin for this route; see
    // `server::auth`). Broker-classified calls (shell, file writes
    // outside the workspace, outbound sends, skill installs,
    // credential fills) additionally go through the SAME broker
    // evaluation a bot turn gets — floor → exact grant → park on an
    // approval card — under a synthetic non-turn identity
    // (`bot_id = "api_tools_run"`): the desktop user decides parked
    // calls from the Approvals UI exactly like turn-originated ones.
    // Unclassified tools keep the route's historic direct execution.
    //
    // Context the executed tool runs under (stated precisely, audit
    // E13): there is NO bot-turn context on this route — no
    // `BOT_FACTORY_CONTEXT` is installed — so the fs/shell jail falls
    // back to the tools' default root (`tools::fs::tools_root()`:
    // `$BOOM_TOOL_ROOT` when set, else the legacy process root), NOT
    // any bot's per-bot workspace. File classification inside the
    // broker uses that same default root as "own workspace".
    let args_value = Value::Object(args.clone());
    if let Some(classified) = global_broker().classify_call(&tool_name, &args_value) {
        let identity = TurnIdentity {
            bot_id: "api_tools_run".to_string(),
            session_id: "api_tools_run".to_string(),
            turn_key: format!(
                "api_tools_run_{}_{}",
                std::process::id(),
                API_RUN_SEQ.fetch_add(1, Ordering::Relaxed)
            ),
        };
        if let Err(reason) = global_broker()
            .evaluate(&identity, &tool_name, &args_value, &classified, None)
            .await
        {
            return Err(ApiError::new(StatusCode::FORBIDDEN, reason));
        }
    }

    state.api_log(format!("tool_run: {tool_name} requested"));
    match state.tools.run_tool(&tool_name, &args).await {
        Ok(result) => {
            let result: String = result.chars().take(2000).collect();
            state.api_log(format!("tool_run: {tool_name} ok"));
            Ok(Json(json!({ "ok": true, "result": result })))
        }
        Err(e) => {
            let e: String = e.chars().take(500).collect();
            state.api_log(format!("tool_run: {tool_name} error: {e}"));
            Ok(Json(json!({ "ok": false, "error": e })))
        }
    }
}
