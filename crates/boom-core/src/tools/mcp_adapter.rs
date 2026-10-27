//! Glue between `boom-mcp` and boom-core's tool framework.
//!
//! This file exists because the traits are boom-core's: `Tool`,
//! `ToolError` and `ToolRegistry` cannot move, and `boom-mcp` must
//! not depend on this crate (that would be a Cargo cycle). What
//! lives here is only the trait glue: the `Tool` adapter over an
//! MCP tool definition, and the `McpError` → `ToolError` conversion
//! (variant-for-variant, so error text is unchanged).

use std::sync::Arc;

use serde_json::Value;

use boom_mcp::{McpError, McpManager, McpToolDef};

use super::{Tool, ToolError};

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::ToolRegistry;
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
}
