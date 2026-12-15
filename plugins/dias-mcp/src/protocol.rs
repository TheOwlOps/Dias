//! Dias as an MCP server — Anthropic's Model Context Protocol over
//! stdio (newline-delimited JSON-RPC 2.0).
//!
//! Dias's connectors (Gmail, Email/IMAP, Facebook/Instagram/Threads
//! via the social connector, GitHub, Spotify, …) already register
//! their capabilities as Dias tools. This module serves a
//! [`ToolCatalog`] over the standard MCP wire protocol so ANY MCP
//! client (Dias itself, Claude Desktop, other agents) can connect
//! and call them — the same tools, one protocol. The catalog is
//! dias-core's `ToolRegistry`, plugged in through the trait; this
//! crate knows nothing about the registry itself.
//!
//! Dual-era surface: the legacy era (≤2025-11-25) is served
//! exactly as always — `initialize`, `ping`, `tools/list`,
//! `tools/call`, plus the `notifications/*` no-ops. The modern era
//! (spec 2026-07-28) is served alongside it: `server/discover`
//! advertises both eras, and a request carrying the modern `_meta`
//! envelope gets modern-shaped results (`resultType`, the
//! `io.modelcontextprotocol/serverInfo` result `_meta`, and
//! `ttlMs`/`cacheScope` on `tools/list`). Legacy requests get
//! byte-identical legacy responses — the era of a response is
//! decided per request, from the request itself. Tool failures are
//! returned in-band (`isError: true`) as the spec requires;
//! protocol failures are JSON-RPC errors (-32700/-32601/-32602).
//!
//! Run it via the `dias-mcp` binary. Credentials come from the same
//! `$DIAS_HOME/connectors/*.json` store the desktop app uses —
//! connect a service in Dias first, then any MCP client can use it.

use std::sync::Arc;

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const PROTOCOL_VERSIONS: [&str; 4] = ["2025-03-26", "2024-11-05", "2025-06-18", "2026-07-28"];
const LATEST_PROTOCOL: &str = "2025-03-26";

/// The modern-era revision (MCP spec 2026-07-28). A request is
/// modern when its `_meta` envelope names this revision (or a
/// later one — ISO dates order lexicographically); modern requests
/// skip the handshake entirely and call `server/discover` and the
/// tool methods directly.
const MODERN_PROTOCOL: &str = "2026-07-28";
const META_PROTOCOL_VERSION: &str = "io.modelcontextprotocol/protocolVersion";
const META_SERVER_INFO: &str = "io.modelcontextprotocol/serverInfo";

/// Is this request a modern-era one? Decided from the request's
/// own `_meta` envelope — the modern era has no connection state
/// to consult.
fn is_modern_request(params: &Value) -> bool {
    params
        .get("_meta")
        .and_then(|m| m.get(META_PROTOCOL_VERSION))
        .and_then(Value::as_str)
        .map(|v| v >= MODERN_PROTOCOL)
        .unwrap_or(false)
}

/// Decorate a result for a modern-era requester: the required
/// `resultType` discriminator and the server's identity in the
/// result `_meta` (the modern spec's per-result identification).
fn modernize_result(result: &mut Value, version: &str) {
    if let Some(obj) = result.as_object_mut() {
        obj.insert("resultType".to_string(), json!("complete"));
        obj.insert(
            "_meta".to_string(),
            json!({ META_SERVER_INFO: { "name": "dias", "version": version } }),
        );
    }
}

/// One tool as the protocol sees it: name, description, input schema.
pub struct ServerTool {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

/// Why a catalog call failed — the two outcomes the protocol keeps
/// distinct: an unknown tool is a JSON-RPC error (-32602), an
/// execution failure is an in-band result with `isError: true`.
pub enum ServerCallError {
    UnknownTool(String),
    Failed(String),
}

/// The tool source the protocol serves. dias-core implements this
/// for its `ToolRegistry` in its staying adapter
/// (`tools::mcp_adapter`); this crate defines the trait so the
/// protocol never depends on the registry (dependency cycle).
#[async_trait::async_trait]
pub trait ToolCatalog: Send + Sync {
    fn tools(&self) -> Vec<ServerTool>;
    async fn call(&self, name: &str, args: Value) -> Result<Value, ServerCallError>;
}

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
/// unit-tested in `protocol_tests.rs`.
///
/// `version` is the *serving binary's* version, reported as
/// `serverInfo.version` — passed in by the caller because
/// `env!("CARGO_PKG_VERSION")` evaluated here would report this
/// crate's version instead of dias-core's.
pub async fn handle_message(catalog: &dyn ToolCatalog, msg: &Value, version: &str) -> Option<Value> {
    let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
    let is_notification = msg.get("id").is_none() || method.starts_with("notifications/");
    if is_notification {
        return None;
    }
    let id = msg.get("id").cloned().unwrap_or(Value::Null);
    let params = msg.get("params").cloned().unwrap_or(Value::Null);
    let modern = is_modern_request(&params);
    let out = match method {
        "server/discover" => result(
            id,
            json!({
                "resultType": "complete",
                "supportedVersions": ["2026-07-28", "2025-06-18", "2025-03-26", "2024-11-05"],
                "capabilities": { "tools": { "listChanged": false } },
                "serverInfo": {
                    "name": "dias",
                    "version": version,
                },
                "_meta": { META_SERVER_INFO: { "name": "dias", "version": version } },
            }),
        ),
        "initialize" => {
            let requested = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or("");
            let version_negotiated = if PROTOCOL_VERSIONS.contains(&requested) {
                requested
            } else {
                LATEST_PROTOCOL
            };
            result(
                id,
                json!({
                    "protocolVersion": version_negotiated,
                    "capabilities": { "tools": { "listChanged": false } },
                    "serverInfo": {
                        "name": "dias",
                        "version": version,
                    }
                }),
            )
        }
        "ping" => result(id, json!({})),
        "tools/list" => {
            let mut tools = Vec::new();
            for tool in catalog.tools() {
                let mut schema = tool.input_schema;
                // MCP requires an object schema; wrap anything else.
                if !schema.is_object() {
                    schema = json!({ "type": "object", "properties": {} });
                }
                tools.push(json!({
                    "name": tool.name,
                    "description": tool.description,
                    "inputSchema": schema,
                }));
            }
            let mut res = json!({ "tools": tools });
            if modern {
                // CacheableResult (SEP-2549): the served set changes
                // as connectors connect and disconnect, so the only
                // honest freshness is none — re-ask every time, and
                // never let a shared intermediary cache the answer.
                if let Some(obj) = res.as_object_mut() {
                    obj.insert("ttlMs".to_string(), json!(0));
                    obj.insert("cacheScope".to_string(), json!("private"));
                }
                modernize_result(&mut res, version);
            }
            result(id, res)
        }
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            match catalog.call(name, args).await {
                Err(ServerCallError::UnknownTool(n)) => {
                    error(id, -32602, &format!("unknown tool: {n}"))
                }
                Err(ServerCallError::Failed(m)) => {
                    let mut res = json!({
                        "content": [{ "type": "text", "text": m }],
                        "isError": true,
                    });
                    if modern {
                        modernize_result(&mut res, version);
                    }
                    result(id, res)
                }
                Ok(value) => {
                    let text = match &value {
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    };
                    let mut res = json!({
                        "content": [{ "type": "text", "text": text }],
                        "isError": false,
                    });
                    if modern {
                        modernize_result(&mut res, version);
                    }
                    result(id, res)
                }
            }
        }
        _ => error(id, -32601, &format!("method not found: {method}")),
    };
    Some(out)
}

/// Serve MCP on stdio until stdin closes. One JSON object per line,
/// one response line per request (notifications get none).
pub async fn serve_stdio(catalog: Arc<dyn ToolCatalog>, version: &str) {
    let version = version.to_string();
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
        if let Some(resp) = handle_message(&*catalog, &msg, &version).await {
            let _ = stdout.write_all(format!("{resp}\n").as_bytes()).await;
            let _ = stdout.flush().await;
        }
    }
}
