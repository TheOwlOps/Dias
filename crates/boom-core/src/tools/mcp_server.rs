//! Boom as an MCP server — Anthropic's Model Context Protocol over
//! stdio (newline-delimited JSON-RPC 2.0).
//!
//! Boom's connectors (Gmail, Email/IMAP, Facebook/Instagram/Threads
//! via the social connector, GitHub, Spotify, …) already register
//! their capabilities as Boom tools. This module serves a
//! [`ToolRegistry`] over the standard MCP wire protocol so ANY MCP
//! client (Boom itself, Claude Desktop, other agents) can connect
//! and call them — the same tools, one protocol.
//!
//! Implemented methods (MCP spec, protocol 2025-03-26):
//! `initialize`, `ping`, `tools/list`, `tools/call`, plus the
//! `notifications/*` no-ops. Tool failures are returned in-band
//! (`isError: true`) as the spec requires; protocol failures are
//! JSON-RPC errors (-32700/-32601/-32602).
//!
//! Run it via the `boom-mcp` binary. Credentials come from the same
//! `$BOOM_HOME/connectors/*.json` store the desktop app uses —
//! connect a service in Boom first, then any MCP client can use it.

use std::sync::Arc;

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use super::ToolRegistry;

const PROTOCOL_VERSIONS: [&str; 3] = ["2025-03-26", "2024-11-05", "2025-06-18"];
const LATEST_PROTOCOL: &str = "2025-03-26";

fn result(id: Value, value: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": value })
}

fn error(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message }
    })
}

/// Handle one JSON-RPC message. Returns `None` for notifications
/// (which never get a response). Pure apart from tool execution —
/// unit-tested in `mcp_server_tests.rs`.
pub async fn handle_message(registry: &ToolRegistry, msg: &Value) -> Option<Value> {
    let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
    let is_notification = msg.get("id").is_none() || method.starts_with("notifications/");
    if is_notification {
        return None;
    }
    let id = msg.get("id").cloned().unwrap_or(Value::Null);
    let params = msg.get("params").cloned().unwrap_or(Value::Null);
    let out = match method {
        "initialize" => {
            let requested = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or("");
            let version = if PROTOCOL_VERSIONS.contains(&requested) {
                requested
            } else {
                LATEST_PROTOCOL
            };
            result(
                id,
                json!({
                    "protocolVersion": version,
                    "capabilities": { "tools": { "listChanged": false } },
                    "serverInfo": {
                        "name": "boom",
                        "version": env!("CARGO_PKG_VERSION"),
                    }
                }),
            )
        }
        "ping" => result(id, json!({})),
        "tools/list" => {
            let mut tools = Vec::new();
            for name in registry.tool_names() {
                if let Some(tool) = registry.get(&name) {
                    let mut schema = tool.schema();
                    // MCP requires an object schema; wrap anything else.
                    if !schema.is_object() {
                        schema = json!({ "type": "object", "properties": {} });
                    }
                    tools.push(json!({
                        "name": tool.name(),
                        "description": tool.description(),
                        "inputSchema": schema,
                    }));
                }
            }
            result(id, json!({ "tools": tools }))
        }
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            match registry.get(name) {
                None => error(id, -32602, &format!("unknown tool: {name}")),
                Some(tool) => match tool.execute(args).await {
                    Ok(value) => {
                        let text = match &value {
                            Value::String(s) => s.clone(),
                            other => other.to_string(),
                        };
                        result(
                            id,
                            json!({
                                "content": [{ "type": "text", "text": text }],
                                "isError": false,
                            }),
                        )
                    }
                    Err(e) => result(
                        id,
                        json!({
                            "content": [{ "type": "text", "text": e.to_string() }],
                            "isError": true,
                        }),
                    ),
                },
            }
        }
        _ => error(id, -32601, &format!("method not found: {method}")),
    };
    Some(out)
}

/// Serve MCP on stdio until stdin closes. One JSON object per line,
/// one response line per request (notifications get none).
pub async fn serve_stdio(registry: ToolRegistry) {
    let registry = Arc::new(registry);
    let stdin = tokio::io::stdin();
    let mut lines = BufReader::new(stdin).lines();
    let mut stdout = tokio::io::stdout();
    while let Ok(Some(line)) = lines.next_line().await {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(_) => {
                let resp = error(Value::Null, -32700, "parse error");
                let _ = stdout
                    .write_all(format!("{resp}\n").as_bytes())
                    .await;
                let _ = stdout.flush().await;
                continue;
            }
        };
        if let Some(resp) = handle_message(&registry, &msg).await {
            let _ = stdout.write_all(format!("{resp}\n").as_bytes()).await;
            let _ = stdout.flush().await;
        }
    }
}
