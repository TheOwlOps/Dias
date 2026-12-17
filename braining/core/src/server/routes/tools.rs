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

    // Secret-shield F1 (on top of GĐ0, audit E13): everything below —
    // broker classification, evaluation and execution — runs with
    // the fs/shell jail pinned to a dedicated machine workspace for
    // this route's synthetic identity:
    // `$DIAS_HOME/bots/api_tools_run/machine/workspace`, the same
    // per-identity machine-workspace semantics a bot turn gets (see
    // `tools::fs::FS_JAIL_OVERRIDE`). Files in the store proper
    // (`$DIAS_HOME/.api_token`, `providers.json`, `channels/…`) are
    // therefore OUT of reach through this route even for a caller
    // holding the token, no matter what the server's cwd or
    // `$DIAS_TOOL_ROOT` is; a trial-run can only touch its own
    // sandbox workspace. There is still NO bot-turn context — no
    // `BOT_FACTORY_CONTEXT` is installed, so identity-sensitive tools
    // keep seeing "no turn"; only the fs/shell root is pinned.
    let jail_root = crate::tools::fs::machine_workspace("api_tools_run");
    crate::tools::fs::with_fs_jail(
        jail_root,
        run_tool_jail_scoped(state, tool_name, args),
    )
    .await
}

/// The jail-scoped body of [`run_tool`] (secret-shield F1): broker
/// evaluation + execution + shield-redacted results, all inside the
/// fs jail installed by the caller.
async fn run_tool_jail_scoped(
    state: AppState,
    tool_name: String,
    args: serde_json::Map<String, Value>,
) -> Result<Json<Value>, ApiError> {
    // Secret-egress GĐ0 (audit E13): this route used to execute ANY
    // tool with no broker evaluation and no turn context — reachable
    // from a bot's own shell via a loopback `curl` (the auth layer now
    // requires a valid token for this route, no Origin bypass; see
    // `server::auth`). Broker-classified calls (shell, file writes
    // outside the workspace, outbound sends, skill installs,
    // credential fills) additionally go through the SAME broker
    // evaluation a bot turn gets — floor → exact grant → park on an
    // approval card — under a synthetic non-turn identity
    // (`bot_id = "api_tools_run"`): the desktop user decides parked
    // calls from the Approvals UI exactly like turn-originated ones.
    // Unclassified tools keep the route's historic direct execution.
    // File classification inside the broker sees the pinned jail root
    // as "own workspace" (`tools::fs::active_root`).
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
            autonomous: false,
        };
        if let Err(reason) = global_broker()
            .evaluate(&identity, &tool_name, &args_value, &classified, None)
            .await
        {
            return Err(ApiError::new(StatusCode::FORBIDDEN, reason));
        }
    }

    if let Some(reviewed) = global_broker().classify_reviewed_call(&tool_name, &args_value) {
        let identity = TurnIdentity {
            bot_id: "api_tools_run".to_string(),
            session_id: "api_tools_run".to_string(),
            turn_key: format!("api_tools_run_{}_{}", std::process::id(), API_RUN_SEQ.fetch_add(1, Ordering::Relaxed)),
            autonomous: false,
        };
        if let Err(reason) = global_broker().evaluate_reviewed(&identity, &tool_name, &args_value, &reviewed, None).await {
            return Err(ApiError::new(StatusCode::FORBIDDEN, reason));
        }
    }

    state.api_log(format!("tool_run: {tool_name} requested"));
    match state.tools.run_tool(&tool_name, &args).await {
        Ok(result) => {
            // Secret-shield F1, defense in depth: results leaving
            // this route pass through the GĐ1 known-value shield
            // BEFORE truncation, so a secret a jailed read (or any
            // other tool) legitimately surfaces — e.g. planted in a
            // workspace file — comes back as `[REDACTED:<class>]`,
            // never raw. Only class labels are logged, never values.
            let (result, classes) = crate::security::shield().redact(&result);
            if !classes.is_empty() {
                let labels: Vec<&str> = classes.iter().map(|c| c.label()).collect();
                state.api_log(format!(
                    "tool_run: {tool_name} redacted known secret(s) [{}] from result",
                    labels.join(", ")
                ));
            }
            let result: String = result.chars().take(2000).collect();
            state.api_log(format!("tool_run: {tool_name} ok"));
            Ok(Json(json!({ "ok": true, "result": result })))
        }
        Err(e) => {
            // Errors get the same shield pass: a tool error string
            // can echo file content or a credential-bearing URL.
            let (e, _) = crate::security::shield().redact(&e);
            let e: String = e.chars().take(500).collect();
            state.api_log(format!("tool_run: {tool_name} error: {e}"));
            Ok(Json(json!({ "ok": false, "error": e })))
        }
    }
}
