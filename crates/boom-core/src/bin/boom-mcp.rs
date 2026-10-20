//! `boom-mcp` — Boom's connectors as a standard MCP server (stdio).
//!
//! Spawn it from any MCP client config:
//!   { "command": "boom-mcp", "args": [] }
//!
//! It serves the tools of all 18 Boom connectors (Gmail, Email,
//! Facebook/Instagram/Threads, GitHub, Spotify, …) over the Model
//! Context Protocol. Credentials are read from the same
//! `$BOOM_HOME/connectors/*.json` store the desktop app writes —
//! connect the service in Boom → Settings → Plugins first.

use boom_core::connectors::ConnectorRegistry;
use boom_core::tools::{mcp_server, ToolRegistry};

#[tokio::main]
async fn main() {
    let mut registry = ToolRegistry::default();
    ConnectorRegistry::new().register_all_tools(&mut registry);
    mcp_server::serve_stdio(registry).await;
}
