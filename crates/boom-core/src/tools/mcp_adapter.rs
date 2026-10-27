//! Glue between `boom-mcp` and boom-core's tool framework.
//!
//! This file exists because the traits are boom-core's: `Tool`,
//! `ToolError` and `ToolRegistry` cannot move, and `boom-mcp` must
//! not depend on this crate (that would be a Cargo cycle). What
//! lives here is only the trait glue: the `Tool` adapter over an
//! MCP tool definition, the `McpError` → `ToolError` conversion
//! (variant-for-variant, so error text is unchanged), and the
//! `ToolCatalog` impl that lets the `boom-mcp` binary serve this
//! registry over the MCP protocol.

use std::sync::Arc;

use serde_json::Value;

use boom_mcp::{McpError, McpManager, McpToolDef};

use super::{Tool, ToolError, ToolRegistry};

/// A single MCP tool as a native [`Tool`].
pub struct McpTool {
    manager: Arc<McpManager>,
    def: McpToolDef,
}

impl McpTool {
    pub fn new(manager: Arc<McpManager>, def: McpToolDef) -> Self {
        Self { manager, def }
    }
}

#[async_trait::async_trait]
impl Tool for McpTool {
    fn name(&self) -> &str {
        &self.def.boom_name
    }

    fn description(&self) -> &str {
        &self.def.description
    }

    fn schema(&self) -> Value {
        self.def.input_schema.clone()
    }

    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        self.manager
            .call_tool(&self.def.server, &self.def.tool, args)
            .await
            .map_err(ToolError::from)
    }
}

/// The one conversion point between the two error types.
/// Variant-for-variant with identical `Display` strings, so error
/// text reaching the model/UI is byte-identical to before the move.
impl From<McpError> for ToolError {
    fn from(e: McpError) -> Self {
        match e {
            McpError::InvalidArgs(m) => ToolError::InvalidArgs(m),
            McpError::Io(e) => ToolError::Io(e),
            McpError::Timeout(s) => ToolError::Timeout(s),
            McpError::NotFound(m) => ToolError::NotFound(m),
            McpError::Blocked(m) => ToolError::Blocked(m),
            McpError::Other(m) => ToolError::Other(m),
        }
    }
}

/// Serve this registry over the MCP protocol (used by the
/// `boom-mcp` binary). Unknown tool → the protocol's -32602;
/// execution failure → in-band `isError` (see `boom_mcp::protocol`).
#[async_trait::async_trait]
impl boom_mcp::protocol::ToolCatalog for ToolRegistry {
    fn tools(&self) -> Vec<boom_mcp::protocol::ServerTool> {
        let mut out = Vec::new();
        for name in self.tool_names() {
            if let Some(tool) = self.get(&name) {
                out.push(boom_mcp::protocol::ServerTool {
                    name: tool.name().to_string(),
                    description: tool.description().to_string(),
                    input_schema: tool.schema(),
                });
            }
        }
        out
    }

    async fn call(
        &self,
        name: &str,
        args: Value,
    ) -> Result<Value, boom_mcp::protocol::ServerCallError> {
        use boom_mcp::protocol::ServerCallError;
        match self.get(name) {
            None => Err(ServerCallError::UnknownTool(name.to_string())),
            Some(tool) => tool
                .execute(args)
                .await
                .map_err(|e| ServerCallError::Failed(e.to_string())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use boom_mcp::{McpConfig, McpServerConfig};
    use serde_json::json;
    use std::collections::HashMap;

    /// Full stack: manager → refresh → ToolRegistry → dispatch.
    /// (Lives here, not in `boom-mcp`, because it tests boom-core's
    /// registry integration; the manager is pointed at a temp
    /// `mcp.json` via `with_config_path`.)
    #[tokio::test]
    async fn registry_serves_mcp_tools_after_refresh() {
        let script = r#"python3 -c "
import sys, json
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    req = json.loads(line)
    rid = req.get('id')
    method = req.get('method')
    if method == 'initialize':
        res = {'result': {'protocolVersion': '2024-11-05', 'capabilities': {}, 'serverInfo': {'name': 'fake'}}}
    elif method == 'tools/list':
        res = {'result': {'tools': [{'name': 'echo', 'description': 'echoes', 'inputSchema': {'type': 'object', 'properties': {'text': {'type': 'string'}}}}]}}
    elif method == 'tools/call':
        txt = req['params']['arguments'].get('text', '')
        res = {'result': {'content': [{'type': 'text', 'text': 'echo:' + str(txt)}]}}
    else:
        res = {'result': {}}
    if rid is not None: res['id'] = rid
    res['jsonrpc'] = '2.0'
    sys.stdout.write(json.dumps(res) + '\n'); sys.stdout.flush()
""#;
        let dir = tempfile::tempdir().unwrap();
        let cfg = McpConfig {
            mcp_servers: [(
                "fake".to_string(),
                McpServerConfig {
                    command: "sh".to_string(),
                    args: vec!["-c".to_string(), script.to_string()],
                    env: HashMap::new(),
                    disabled: false,
                    ..Default::default()
                },
            )]
            .into_iter()
            .collect(),
        };
        let cfg_path = dir.path().join("mcp.json");
        std::fs::write(
            &cfg_path,
            serde_json::to_string_pretty(&cfg).unwrap(),
        )
        .unwrap();
        let mgr = McpManager::with_config_path(cfg_path);
        let n = mgr.refresh().await.expect("refresh");
        assert_eq!(n, 1);

        // Registry integration.
        let mut reg = ToolRegistry::with_builtins();
        assert!(!reg.tool_names().contains(&"mcp_fake_echo".to_string()));
        reg.set_mcp_manager(mgr.clone());
        assert!(reg.tool_names().contains(&"mcp_fake_echo".to_string()));
        let defs = reg.function_definitions();
        assert!(defs.iter().any(|d| d["name"] == "mcp_fake_echo"));

        // Dispatch through the registry hits the live subprocess.
        let out = reg
            .dispatch("mcp_fake_echo", json!({"text": "hello"}))
            .await;
        assert_eq!(out, json!("echo:hello"), "unexpected dispatch output: {out}");

        // Statuses report the running server.
        let statuses = mgr.statuses().await;
        assert_eq!(statuses.len(), 1);
        assert!(statuses[0].running);
        assert_eq!(statuses[0].tool_count, 1);
    }

    /// The protocol serving boom-core's real registry: connector
    /// tools are exposed with object schemas. (This half of the old
    /// `mcp_server_tests` stays in boom-core — it needs
    /// `ConnectorRegistry`, which cannot move.)
    #[tokio::test]
    async fn protocol_lists_connector_tools_with_schemas() {
        let mut reg = ToolRegistry::default();
        crate::connectors::ConnectorRegistry::new().register_all_tools(&mut reg);
        let resp = boom_mcp::protocol::handle_message(
            &reg,
            &json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
            env!("CARGO_PKG_VERSION"),
        )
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
}
