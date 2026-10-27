//! MCP server management routes.
//!
//! `GET /api/mcp/servers` → `{servers, count}` (env values never leave
//! the backend — only key names are reported).
//! `PUT /api/mcp/servers` — body `{mcp_servers: {name: {command, args,
//! env, disabled}}}` (the Claude-style `mcpServers` key is accepted as
//! an alias) → `{ok: true}`. An empty env value keeps the stored
//! secret, so the UI can round-trip configs without seeing secrets.
//! HTTP-transport entries instead carry `{transport: "http", url,
//! headers}`; an empty header value likewise keeps the stored secret.
//! `PUT /api/mcp/servers/{name}` — body is a single server config
//! object (same fields as one entry of the whole-config PUT) →
//! `{ok: true}`; touches only that server.
//! `DELETE /api/mcp/servers/{name}` → `{ok: true}`.
//! `POST /api/mcp/servers/{name}/refresh` — restart the server and relist
//! its tools → `{ok: true, tool_count}`.
//! `GET /api/mcp/servers/{name}/log` → `{name, log}` — the server's
//! streamed `notifications/message` lines (HTTP transport only; 404
//! when the server has no live stream log).

use std::path::{Path as FsPath, PathBuf};

use axum::{
    extract::{Path, State},
    Json,
};
use serde_json::{json, Value};

use boom_mcp::{McpConfig, McpServerConfig};

use super::super::{state::AppState, ApiError, JsonBody};

fn tool_error(e: boom_mcp::McpError) -> ApiError {
    use boom_mcp::McpError as TE;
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

/// Extract the servers map from a `PUT /api/mcp/servers` body (the
/// request object, already unwrapped from [`super::super::JsonBody`]).
/// Accepts the canonical `mcp_servers` key and the Claude-style
/// `mcpServers` alias (canonical wins when both are present); a body
/// with neither key (or a non-object value) is a 400.
fn mcp_servers_map(
    body: &serde_json::Map<String, Value>,
) -> Result<&serde_json::Map<String, Value>, ApiError> {
    body.get("mcp_servers")
        .or_else(|| body.get("mcpServers"))
        .and_then(Value::as_object)
        .ok_or_else(|| {
            ApiError::bad_request(
                "body must contain {mcp_servers: {...}} (or {mcpServers: {...}})",
            )
        })
}

/// `PUT /api/mcp/servers` — replace the whole MCP config.
pub async fn put_mcp_servers(
    State(state): State<AppState>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    let servers = mcp_servers_map(&body)?;
    let mut cfg = McpConfig::default();
    for (name, v) in servers {
        cfg.mcp_servers.insert(name.clone(), parse_server_config(v)?);
    }
    state.mcp.save_config(cfg).await.map_err(tool_error)?;
    Ok(Json(json!({ "ok": true })))
}

/// `PUT /api/mcp/servers/{name}` — add or update ONE server; the body
/// is a single server config object. Other servers are not stopped
/// or refreshed.
pub async fn put_mcp_server(
    State(state): State<AppState>,
    Path(name): Path<String>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    if name.trim().is_empty() {
        return Err(ApiError::bad_request("server name is required"));
    }
    let srv = parse_server_config(&Value::Object(body))?;
    state.mcp.upsert_server(&name, srv).await.map_err(tool_error)?;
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

/// `POST /api/mcp/servers/{name}/refresh` — restart + relist tools.
pub async fn refresh_mcp_server(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if name.trim().is_empty() {
        return Err(ApiError::bad_request("server name is required"));
    }
    // Restart + relist ONLY this server; other servers are untouched.
    let tool_count = match state.mcp.refresh_server(&name).await {
        Ok(count) => count,
        Err(boom_mcp::McpError::NotFound(m)) => return Err(ApiError::not_found(m)),
        Err(e) => {
            return Err(ApiError::new(
                axum::http::StatusCode::BAD_GATEWAY,
                format!("mcp: server '{name}' failed: {e}"),
            ));
        }
    };
    Ok(Json(json!({ "ok": true, "tool_count": tool_count })))
}

/// `GET /api/mcp/servers/{name}/log` — the server's streamed
/// `notifications/message` log lines (oldest first). Only HTTP
/// servers with a live server-initiated stream have a log; anything
/// else is a 404.
pub async fn get_mcp_server_log(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if name.trim().is_empty() {
        return Err(ApiError::bad_request("server name is required"));
    }
    let log = state
        .mcp
        .server_log(&name)
        .await
        .ok_or_else(|| ApiError::not_found(format!("mcp server log not available: '{name}'")))?;
    Ok(Json(json!({ "name": name, "log": log })))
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

/// Path of a bundled sidecar binary sitting next to the current
/// executable (Tauri externalBin layout), or `None` when the current
/// exe path cannot be determined.
fn sidecar_sibling(exe_name: &str) -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(exe_name)))
}

/// JSON payload for `GET /api/mcp/facebook-personal-server`, split out
/// from the handler so tests can drive it with fixture paths.
/// `session_present` reflects a saved bridge session at
/// `$BOOM_HOME/facebook_personal/appstate.json` — the file the
/// facebook-personal bridge writes after a successful browser login.
fn facebook_personal_payload(path: Option<&FsPath>, home: &FsPath) -> Value {
    json!({
        "path": path.map(|p| p.to_string_lossy().to_string()),
        "available": path.map(|p| p.exists()).unwrap_or(false),
        "session_present": home
            .join("facebook_personal")
            .join("appstate.json")
            .is_file(),
    })
}

/// `GET /api/mcp/facebook-personal-server` — where the bundled
/// `facebook-personal-bridge` sidecar lives (same externalBin layout
/// as `boom-mcp`). The desktop panel uses this to register the bridge
/// as an MCP server and to show whether a login session already
/// exists. `available` is false in dev builds where the sidecar was
/// never bundled — reported honestly, like [`boom_server`].
pub async fn facebook_personal_server() -> Json<Value> {
    let exe_name = if cfg!(windows) {
        "facebook-personal-bridge.exe"
    } else {
        "facebook-personal-bridge"
    };
    let path = sidecar_sibling(exe_name);
    Json(facebook_personal_payload(
        path.as_deref(),
        &super::super::state::boom_home_dir(),
    ))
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

    #[test]
    fn mcp_servers_map_accepts_alias_and_canonical() {
        let canonical = json!({"mcp_servers": {"a": {"command": "npx"}}});
        let map = mcp_servers_map(canonical.as_object().unwrap()).unwrap();
        assert!(map.contains_key("a"));

        let aliased = json!({"mcpServers": {"b": {"command": "uvx"}}});
        let map = mcp_servers_map(aliased.as_object().unwrap()).unwrap();
        assert!(map.contains_key("b"));
    }

    #[test]
    fn mcp_servers_map_rejects_neither_key() {
        let empty = json!({});
        assert!(mcp_servers_map(empty.as_object().unwrap()).is_err());
        let wrong_key = json!({"servers": {}});
        assert!(mcp_servers_map(wrong_key.as_object().unwrap()).is_err());
        let non_object = json!({"mcpServers": "nope"});
        assert!(mcp_servers_map(non_object.as_object().unwrap()).is_err());
    }

    #[test]
    fn facebook_personal_payload_reports_missing_binary() {
        let dir = tempfile::tempdir().unwrap();
        // No binary at the resolved path → available:false, path still
        // reported so the panel can show where it looked.
        let missing = dir.path().join("facebook-personal-bridge");
        let payload = facebook_personal_payload(Some(&missing), dir.path());
        assert_eq!(payload["available"], json!(false));
        assert_eq!(
            payload["path"],
            json!(missing.to_string_lossy().to_string())
        );
        // No exe path at all → path:null, available:false.
        let payload = facebook_personal_payload(None, dir.path());
        assert_eq!(payload["available"], json!(false));
        assert!(payload["path"].is_null());
    }

    #[test]
    fn facebook_personal_payload_detects_binary_and_session() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("facebook-personal-bridge");
        std::fs::write(&bin, b"bin").unwrap();
        let payload = facebook_personal_payload(Some(&bin), dir.path());
        assert_eq!(payload["available"], json!(true));
        // No session file yet.
        assert_eq!(payload["session_present"], json!(false));

        let session_dir = dir.path().join("facebook_personal");
        std::fs::create_dir_all(&session_dir).unwrap();
        std::fs::write(session_dir.join("appstate.json"), b"[]").unwrap();
        let payload = facebook_personal_payload(Some(&bin), dir.path());
        assert_eq!(payload["session_present"], json!(true));
    }
}
