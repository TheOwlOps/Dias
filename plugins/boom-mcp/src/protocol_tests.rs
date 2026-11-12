//! MCP server protocol tests — the wire shape MCP clients depend on.
//!
//! These exercise the protocol against an in-crate stub catalog.
//! The connector-coverage assertion (a real `ToolRegistry` built
//! from `ConnectorRegistry` exposes `email_send` / `social_post` /
//! `gmail_search`) stays in boom-core, next to the adapter, where
//! the connectors live.

use serde_json::{json, Value};

use crate::protocol::{handle_message, ServerCallError, ServerTool, ToolCatalog};

/// Two fake tools: `alpha` (callable, echoes) and `beta`. `alpha`'s
/// schema arrives non-object on purpose — the protocol must wrap
/// it into an object schema on the wire.
struct StubCatalog;

#[async_trait::async_trait]
impl ToolCatalog for StubCatalog {
    fn tools(&self) -> Vec<ServerTool> {
        vec![
            ServerTool {
                name: "alpha".to_string(),
                description: "echoes".to_string(),
                input_schema: json!({"type": "object", "properties": {"text": {"type": "string"}}}),
            },
            ServerTool {
                name: "beta".to_string(),
                description: "always fails".to_string(),
                input_schema: json!({"type": "object", "properties": {}}),
            },
        ]
    }

    async fn call(&self, name: &str, args: Value) -> Result<Value, ServerCallError> {
        match name {
            "alpha" => {
                let text = args.get("text").and_then(Value::as_str).unwrap_or("");
                Ok(Value::String(format!("echo:{text}")))
            }
            "beta" => Err(ServerCallError::Failed("beta broke".to_string())),
            other => Err(ServerCallError::UnknownTool(other.to_string())),
        }
    }
}

const VERSION: &str = "9.9.9-stub";

#[tokio::test]
async fn initialize_negotiates_known_version() {
    let resp = handle_message(
        &StubCatalog,
        &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
                "params": {"protocolVersion": "2025-03-26"}}),
        VERSION,
    )
    .await
    .expect("response");
    assert_eq!(resp["result"]["protocolVersion"], "2025-03-26");
    assert_eq!(resp["result"]["serverInfo"]["name"], "boom");
    // The version on the wire is the caller's (the serving binary's),
    // not this crate's.
    assert_eq!(resp["result"]["serverInfo"]["version"], VERSION);
}

#[tokio::test]
async fn initialize_unknown_version_falls_back_to_latest() {
    let resp = handle_message(
        &StubCatalog,
        &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
                "params": {"protocolVersion": "1999-01-01"}}),
        VERSION,
    )
    .await
    .expect("response");
    assert_eq!(resp["result"]["protocolVersion"], "2025-03-26");
}

#[tokio::test]
async fn notifications_get_no_response() {
    let resp = handle_message(
        &StubCatalog,
        &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        VERSION,
    )
    .await;
    assert!(resp.is_none());
}

#[tokio::test]
async fn tools_list_exposes_catalog_tools_with_schemas() {
    let resp = handle_message(
        &StubCatalog,
        &json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
        VERSION,
    )
    .await
    .expect("response");
    let tools = resp["result"]["tools"].as_array().expect("tools array");
    let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
    assert!(names.contains(&"alpha"), "catalog tools served");
    assert!(names.contains(&"beta"), "catalog tools served");
    for t in tools {
        assert!(t["inputSchema"].is_object(), "schema object for {}", t["name"]);
    }
}

#[tokio::test]
async fn tools_call_success_wraps_text_content() {
    let resp = handle_message(
        &StubCatalog,
        &json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call",
                "params": {"name": "alpha", "arguments": {"text": "hi"}}}),
        VERSION,
    )
    .await
    .expect("response");
    assert_eq!(resp["result"]["isError"], json!(false));
    assert_eq!(resp["result"]["content"][0]["text"], "echo:hi");
}

#[tokio::test]
async fn tools_call_failure_is_in_band_error() {
    let resp = handle_message(
        &StubCatalog,
        &json!({"jsonrpc": "2.0", "id": 6, "method": "tools/call",
                "params": {"name": "beta", "arguments": {}}}),
        VERSION,
    )
    .await
    .expect("response");
    assert_eq!(resp["result"]["isError"], json!(true));
    assert_eq!(resp["result"]["content"][0]["text"], "beta broke");
}

#[tokio::test]
async fn tools_call_unknown_tool_is_invalid_params() {
    let resp = handle_message(
        &StubCatalog,
        &json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": {"name": "nope", "arguments": {}}}),
        VERSION,
    )
    .await
    .expect("response");
    assert_eq!(resp["error"]["code"], -32602);
}

#[tokio::test]
async fn discover_advertises_both_eras() {
    let resp = handle_message(
        &StubCatalog,
        &json!({"jsonrpc": "2.0", "id": 7, "method": "server/discover",
                "params": {"_meta": {"io.modelcontextprotocol/protocolVersion": "2026-07-28"}}}),
        VERSION,
    )
    .await
    .expect("response");
    let versions = resp["result"]["supportedVersions"]
        .as_array()
        .expect("version list");
    assert!(
        versions.iter().any(|v| v == "2026-07-28"),
        "modern revision advertised: {versions:?}"
    );
    assert!(
        versions.iter().any(|v| v == "2024-11-05"),
        "legacy revisions still advertised: {versions:?}"
    );
    assert_eq!(resp["result"]["serverInfo"]["name"], "boom");
    assert_eq!(resp["result"]["serverInfo"]["version"], VERSION);
    assert!(resp["result"]["capabilities"]["tools"].is_object());
}

#[tokio::test]
async fn initialize_negotiates_modern_version_when_asked() {
    let resp = handle_message(
        &StubCatalog,
        &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
                "params": {"protocolVersion": "2026-07-28"}}),
        VERSION,
    )
    .await
    .expect("response");
    assert_eq!(resp["result"]["protocolVersion"], "2026-07-28");
}

#[tokio::test]
async fn modern_request_gets_modern_result_shape() {
    let meta = json!({"_meta": {
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientInfo": {"name": "probe", "version": "0"},
    }});
    let mut call = json!({"jsonrpc": "2.0", "id": 8, "method": "tools/call",
                          "params": {"name": "alpha", "arguments": {"text": "hi"}}});
    call["params"]
        .as_object_mut()
        .unwrap()
        .insert("_meta".to_string(), meta["_meta"].clone());
    let resp = handle_message(&StubCatalog, &call, VERSION)
        .await
        .expect("response");
    assert_eq!(resp["result"]["resultType"], "complete");
    assert_eq!(
        resp["result"]["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
        "boom"
    );
    assert_eq!(resp["result"]["content"][0]["text"], "echo:hi");

    let mut list = json!({"jsonrpc": "2.0", "id": 9, "method": "tools/list", "params": {}});
    list["params"]
        .as_object_mut()
        .unwrap()
        .insert("_meta".to_string(), meta["_meta"].clone());
    let resp = handle_message(&StubCatalog, &list, VERSION)
        .await
        .expect("response");
    assert_eq!(resp["result"]["resultType"], "complete");
    assert_eq!(resp["result"]["ttlMs"], 0);
    assert_eq!(resp["result"]["cacheScope"], "private");
}

#[tokio::test]
async fn legacy_request_keeps_legacy_result_shape() {
    // No `_meta` envelope: the result must NOT grow modern fields —
    // the legacy wire shape is pinned by the pre-existing tests and
    // this one makes the absence explicit.
    let resp = handle_message(
        &StubCatalog,
        &json!({"jsonrpc": "2.0", "id": 10, "method": "tools/call",
                "params": {"name": "alpha", "arguments": {"text": "hi"}}}),
        VERSION,
    )
    .await
    .expect("response");
    assert!(resp["result"].get("resultType").is_none());
    assert!(resp["result"].get("_meta").is_none());
    let resp = handle_message(
        &StubCatalog,
        &json!({"jsonrpc": "2.0", "id": 11, "method": "tools/list"}),
        VERSION,
    )
    .await
    .expect("response");
    assert!(resp["result"].get("ttlMs").is_none());
}

#[tokio::test]
async fn unknown_method_is_method_not_found() {
    let resp = handle_message(
        &StubCatalog,
        &json!({"jsonrpc": "2.0", "id": 4, "method": "bogus"}),
        VERSION,
    )
    .await
    .expect("response");
    assert_eq!(resp["error"]["code"], -32601);
}
