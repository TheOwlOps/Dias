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
use boom_core::tools::ToolRegistry;

#[tokio::main]
async fn main() {
    let mut registry = ToolRegistry::default();
    ConnectorRegistry::new().register_all_tools(&mut registry);
    // The protocol lives in `boom-mcp`; this binary stays in boom-core
    // (it is the composition root over ConnectorRegistry +
    // ToolRegistry) and passes its own crate version so the wire's
    // `serverInfo.version` keeps reporting boom-core's version.
    boom_mcp::protocol::serve_stdio(
        std::sync::Arc::new(registry),
        env!("CARGO_PKG_VERSION"),
    )
    .await;
}
