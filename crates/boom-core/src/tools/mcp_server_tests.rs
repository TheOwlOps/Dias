//! MCP server protocol tests — the wire shape MCP clients depend on.

use super::mcp_server::handle_message;
use crate::connectors::ConnectorRegistry;
use crate::tools::ToolRegistry;
use serde_json::json;

fn registry() -> ToolRegistry {
    let mut reg = ToolRegistry::default();
    ConnectorRegistry::new().register_all_tools(&mut reg);
    reg
}

#[tokio::test]
async fn initialize_negotiates_known_version() {
    let reg = registry();
    let resp = handle_message(
        &reg,
        &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
                "params": {"protocolVersion": "2025-03-26"}}),
    )
    .await
    .expect("response");
    assert_eq!(resp["result"]["protocolVersion"], "2025-03-26");
    assert_eq!(resp["result"]["serverInfo"]["name"], "boom");
}

#[tokio::test]
async fn initialize_unknown_version_falls_back_to_latest() {
    let reg = registry();
    let resp = handle_message(
        &reg,
        &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
                "params": {"protocolVersion": "1999-01-01"}}),
    )
    .await
    .expect("response");
    assert_eq!(resp["result"]["protocolVersion"], "2025-03-26");
}

#[tokio::test]
async fn notifications_get_no_response() {
    let reg = registry();
    let resp = handle_message(
        &reg,
        &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
    )
    .await;
    assert!(resp.is_none());
}

#[tokio::test]
async fn tools_list_exposes_connector_tools_with_schemas() {
    let reg = registry();
    let resp = handle_message(&reg, &json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}))
        .await
        .expect("response");
    let tools = resp["result"]["tools"].as_array().expect("tools array");
    let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
    assert!(names.contains(&"email_send"), "email tools served");
    assert!(names.contains(&"social_post"), "social (Facebook) tools served");
    assert!(names.contains(&"gmail_search"), "gmail tools served");
    for t in tools {
        assert!(t["inputSchema"].is_object(), "schema object for {}", t["name"]);
    }
}

#[tokio::test]
async fn tools_call_unknown_tool_is_invalid_params() {
    let reg = registry();
    let resp = handle_message(
        &reg,
        &json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": {"name": "nope", "arguments": {}}}),
    )
    .await
    .expect("response");
    assert_eq!(resp["error"]["code"], -32602);
}

#[tokio::test]
async fn unknown_method_is_method_not_found() {
    let reg = registry();
    let resp = handle_message(&reg, &json!({"jsonrpc": "2.0", "id": 4, "method": "bogus"}))
        .await
        .expect("response");
    assert_eq!(resp["error"]["code"], -32601);
}
