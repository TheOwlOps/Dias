//! MCP server management routes.
//!
//! `GET /api/mcp/servers` → `{servers, count}` (env values never leave
//! the backend — only key names are reported).
//! `PUT /api/mcp/servers` — body `{mcp_servers: {name: {command, args,
//! env, disabled}}}` → `{ok: true}`. An empty env value keeps the stored
//! secret, so the UI can round-trip configs without seeing secrets.
//! HTTP-transport entries instead carry `{transport: "http", url,
//! headers}`; an empty header value likewise keeps the stored secret.
//! `DELETE /api/mcp/servers/{name}` → `{ok: true}`.
//! `POST /api/mcp/servers/{name}/refresh` — restart the server and relist
//! its tools → `{ok: true, tool_count}`.

use axum::{
    extract::{Path, State},
    Json,
};
use serde_json::{json, Value};

use super::super::{state::AppState, ApiError, JsonBody};
use crate::tools::mcp::{McpConfig, McpServerConfig};

fn tool_error(e: crate::tools::ToolError) -> ApiError {
    use crate::tools::ToolError as TE;
    match e {
        TE::InvalidArgs(m) => ApiError::bad_request(m),
        TE::NotFound(m) => ApiError::not_found(m),
        TE::Blocked(m) => ApiError::new(axum::http::StatusCode::FORBIDDEN, m),
        TE::Timeout(s) => ApiError::new(
            axum::http::StatusCode::GATEWAY_TIMEOUT,
            format!("mcp: timed out after {s}s"),
        ),
        other => ApiError::new(
            axum::http::StatusCode::BAD_GATEWAY,
            format!("mcp: {other}"),
        ),
    }
}

/// `GET /api/mcp/servers` → `{servers, count}`.
pub async fn list_mcp_servers(State(state): State<AppState>) -> Json<Value> {
    let statuses = state.mcp.statuses().await;
    Json(json!({ "servers": statuses, "count": statuses.len() }))
}

fn parse_server_config(v: &Value) -> Result<McpServerConfig, ApiError> {
    let obj = v
        .as_object()
        .ok_or_else(|| ApiError::bad_request("server entry must be an object"))?;
    let command = obj
        .get("command")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let args = obj
        .get("args")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let env = obj
        .get("env")
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                .collect()
        })
        .unwrap_or_default();
    let disabled = obj
        .get("disabled")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let transport = obj
        .get("transport")
        .and_then(Value::as_str)
        .map(str::to_string);
    let url = obj
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let headers = obj
        .get("headers")
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                .collect()
        })
        .unwrap_or_default();
    Ok(McpServerConfig {
        command,
        args,
        env,
        disabled,
        transport,
        url,
        headers,
    })
}

/// `PUT /api/mcp/servers` — replace the whole MCP config.
pub async fn put_mcp_servers(
    State(state): State<AppState>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    let servers = body
        .get("mcp_servers")
        .and_then(Value::as_object)
        .ok_or_else(|| ApiError::bad_request("body must contain {mcp_servers: {...}}"))?;
    let mut cfg = McpConfig::default();
    for (name, v) in servers {
        cfg.mcp_servers.insert(name.clone(), parse_server_config(v)?);
    }
    state.mcp.save_config(cfg).await.map_err(tool_error)?;
    Ok(Json(json!({ "ok": true })))
}

/// `DELETE /api/mcp/servers/{name}`.
pub async fn delete_mcp_server(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if name.trim().is_empty() {
        return Err(ApiError::bad_request("server name is required"));
    }
    let removed = state.mcp.remove_server(&name).await.map_err(tool_error)?;
    if !removed {
        return Err(ApiError::not_found(format!("mcp server not found: '{name}'")));
    }
    Ok(Json(json!({ "ok": true })))
}

/// `GET /api/mcp/node` — portable Node.js runtime status.
pub async fn node_status(State(state): State<AppState>) -> Json<Value> {
    Json(json!(state.mcp.node_status().await))
}

/// `POST /api/mcp/node/install` — one-click download + install of the
/// portable Node.js runtime (runs in the background; poll `GET` for
/// progress). `{ok: true, started: bool}`.
pub async fn install_node(State(state): State<AppState>) -> Json<Value> {
    let started = state.mcp.install_node().await;
    Json(json!({ "ok": true, "started": started }))
}

/// `POST /api/mcp/servers/{name}/refresh` — restart + relist tools.
pub async fn refresh_mcp_server(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if name.trim().is_empty() {
        return Err(ApiError::bad_request("server name is required"));
    }
    // Force a re-list of just this server by refreshing everything (cheap:
    // healthy servers answer tools/list in ms).
    let count = state.mcp.refresh().await.map_err(tool_error)?;
    let status = state
        .mcp
        .statuses()
        .await
        .into_iter()
        .find(|s| s.name == name)
        .ok_or_else(|| ApiError::not_found(format!("mcp server not found: '{name}'")))?;
    if let Some(err) = status.error {
        return Err(ApiError::new(
            axum::http::StatusCode::BAD_GATEWAY,
            format!("mcp: server '{name}' failed: {err}"),
        ));
    }
    let _ = count;
    Ok(Json(json!({ "ok": true, "tool_count": status.tool_count })))
}


/// `GET /api/mcp/boom-server` — where the bundled `boom-mcp` sidecar
/// lives. The desktop installer places `boom-mcp(.exe)` next to the
/// app executable (Tauri externalBin); the MCP UI uses this path to
/// register Boom's own connector server with one click. `available`
/// is false in dev builds where the sidecar was never bundled —
/// reported honestly instead of writing a config that cannot spawn.
pub async fn boom_server() -> Json<Value> {
    let exe_name = if cfg!(windows) { "boom-mcp.exe" } else { "boom-mcp" };
    let path = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(exe_name)));
    let available = path.as_ref().map(|p| p.exists()).unwrap_or(false);
    Json(json!({
        "available": available,
        "command": path.map(|p| p.to_string_lossy().to_string()),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_server_config_defaults() {
        let cfg = parse_server_config(&json!({"command": "npx"})).unwrap();
        assert_eq!(cfg.command, "npx");
        assert!(cfg.args.is_empty());
        assert!(!cfg.disabled);
    }

    #[test]
    fn parse_server_config_rejects_non_object() {
        assert!(parse_server_config(&json!("nope")).is_err());
    }
}
