//! `list_mcp_servers` — a bot reads which MCP servers are
//! installed, without being able to change any of them.
//!
//! Installation is an owner action (it runs through the install
//! review screen), so this tool is read-only by construction: it
//! only calls [`McpManager::statuses`] and
//! [`McpManager::cached_tools`], never a mutating manager method.
//! It exists so a bot can answer "which MCP servers do I have /
//! is X running?" truthfully, and can name a missing server to
//! the owner instead of hallucinating one or trying to install
//! it itself. The tool is only visible when the registry has an
//! MCP manager attached (see `ToolRegistry::set_mcp_manager`).

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{json, Value};

use super::{schema_of, Tool, ToolError};

pub struct McpServersTool {
    mgr: Arc<dias_mcp::McpManager>,
}

impl McpServersTool {
    pub fn new(mgr: Arc<dias_mcp::McpManager>) -> Self {
        Self { mgr }
    }
}

#[async_trait]
impl Tool for McpServersTool {
    fn name(&self) -> &str {
        "list_mcp_servers"
    }

    fn description(&self) -> &str {
        "List the MCP servers installed in Dias: for each one, its name, status \
         (running / disabled / error), tool count, approval state, and the names \
         of the tools it currently serves. Read-only — bots cannot install or \
         remove MCP servers; installation is done by the owner through the \
         review screen. If an MCP server you need is missing, tell the owner \
         its name instead of trying to install it yourself. Pass `server` to \
         inspect one installed server in detail."
    }

    fn schema(&self) -> Value {
        schema_of(
            &[(
                "server",
                "string",
                "Optional: only return this one installed MCP server (by its config name), with its served tool names",
            )],
            &[],
        )
    }

    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let filter = args
            .get("server")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());

        // Served tools grouped by their server (McpToolDef.server),
        // listed by their Dias name (mcp_<server>_<tool>).
        let mut tools_by_server: HashMap<String, Vec<String>> = HashMap::new();
        for def in self.mgr.cached_tools() {
            tools_by_server
                .entry(def.server.clone())
                .or_default()
                .push(def.dias_name);
        }
        for tools in tools_by_server.values_mut() {
            tools.sort();
        }

        let statuses = self.mgr.statuses().await;
        let mut servers: Vec<Value> = Vec::new();
        for status in &statuses {
            if let Some(want) = filter {
                if status.name != want {
                    continue;
                }
            }
            let mut v = serde_json::to_value(status).map_err(|e| {
                ToolError::Other(format!("failed to serialize MCP server status: {e}"))
            })?;
            let tools = tools_by_server
                .get(&status.name)
                .cloned()
                .unwrap_or_default();
            if let Some(obj) = v.as_object_mut() {
                obj.insert("tools".to_string(), json!(tools));
            }
            servers.push(v);
        }
        if let Some(want) = filter {
            if servers.is_empty() {
                return Ok(json!({
                    "servers": [],
                    "note": format!("no MCP server named '{want}' is installed"),
                }));
            }
        }
        Ok(json!({ "servers": servers }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::ToolRegistry;

    #[tokio::test]
    async fn registry_without_manager_has_no_list_mcp_servers() {
        let reg = ToolRegistry::default();
        assert!(!reg.tool_names().contains(&"list_mcp_servers".to_string()));
        assert!(reg.get("list_mcp_servers").is_none());
    }

    #[tokio::test]
    async fn registry_with_empty_manager_lists_no_servers() {
        let dir = tempfile::tempdir().unwrap();
        // Missing file → empty config, no servers installed.
        let mgr = dias_mcp::McpManager::with_config_path(dir.path().join("mcp.json"));
        let mut reg = ToolRegistry::default();
        reg.set_mcp_manager(mgr);
        assert!(reg.tool_names().contains(&"list_mcp_servers".to_string()));
        let tool = reg.get("list_mcp_servers").expect("tool resolves");
        assert_eq!(tool.name(), "list_mcp_servers");
        let out = reg
            .dispatch("list_mcp_servers", json!({}))
            .await;
        assert_eq!(out, json!({ "servers": [] }));
        // A named lookup for a server that is not installed is an
        // empty list with a note, not an error.
        let out = reg
            .dispatch("list_mcp_servers", json!({ "server": "nope" }))
            .await;
        assert_eq!(out["servers"], json!([]));
        assert!(out["note"].as_str().unwrap().contains("nope"));
    }
}
