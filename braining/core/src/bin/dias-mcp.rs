//! `dias-mcp` — Dias's connectors as a standard MCP server (stdio).
//!
//! Spawn it from any MCP client config:
//!   { "command": "dias-mcp", "args": [] }
//!
//! It serves the tools of all 18 Dias connectors (Gmail, Email,
//! Facebook/Instagram/Threads, GitHub, Spotify, …) over the Model
//! Context Protocol. Credentials are read from the same
//! `$DIAS_HOME/connectors/*.json` store the desktop app writes —
//! connect the service in Dias → Settings → Plugins first.

use dias_core::connectors::ConnectorRegistry;
use dias_core::tools::ToolRegistry;

#[tokio::main]
async fn main() {
    let mut registry = ToolRegistry::default();
    ConnectorRegistry::new().register_all_tools(&mut registry);
    // The protocol lives in `dias-mcp`; this binary stays in dias-core
    // (it is the composition root over ConnectorRegistry +
    // ToolRegistry) and passes its own crate version so the wire's
    // `serverInfo.version` keeps reporting dias-core's version.
    dias_mcp::protocol::serve_stdio(
        std::sync::Arc::new(registry),
        env!("CARGO_PKG_VERSION"),
    )
    .await;
}
