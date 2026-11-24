//! `boom-mcp` — MCP client, MCP server protocol and plugin discovery
//! for Boom, extracted from `boom-core`.
//!
//! ⚠️ Homonym warning: the repo-root `plugins/` directory (this crate's
//! home) is **source code**; `$BOOM_HOME/plugins/` is a **runtime**
//! directory scanned for `plugin.json` manifests (see
//! [`plugin_registry`]). The runtime path does not change.
//!
//! This crate intentionally has **no** dependency on `boom-core`: the
//! dependency runs the other way (`boom-core` → `boom-mcp`), and
//! boom-core glues the two worlds together in its staying adapter
//! (`tools::mcp_adapter`): `McpTool: impl Tool`,
//! `impl ToolCatalog for ToolRegistry`, and
//! `impl From<McpError> for ToolError`.

pub mod catalog;
pub mod catalog_remote;
pub mod client;
pub mod import;
pub mod modern;
pub mod node_runtime;
pub mod oauth;
pub mod official_registry;
pub mod osv;
pub mod uv_runtime;
pub mod vendored;
pub mod plugin_registry;
pub mod protocol;

#[cfg(test)]
mod protocol_tests;

mod error;
mod home;

pub use client::{
    extract_package_spec, match_catalog_entry, mcp_result_to_json, parse_dotted_version,
    update_available, validate_config, ApprovalDiff, ApprovalInfo, ApprovalRecord, CatalogMatch,
    ConfigChange, ListCacheHint, McpAuthStatus, McpCallOutcome, McpConfig, McpInputAnswerer,
    McpManager, McpServerConfig, McpServerStatus, McpToolDef, ValidationReport,
};
pub use modern::{CallResult, McpEra, McpTaskHandle, McpTaskSnapshot};
pub use catalog::{
    BlockedPackage, BlockedUrlPattern, Catalog, CatalogEntry, CatalogSource, RequiredSecret,
};
pub use catalog_remote::RefreshReport;
pub use error::McpError;
pub use oauth::{
    build_authorize_url, discover, exchange_code, generate_pkce, http_client as oauth_http_client,
    refresh_tokens, register_client, ClientCreds, OAuthDiscovery, OAuthRecord, OAuthStore,
    Pkce, ServerAuthState, TokenError, TokenSet,
};
pub use import::{BlockedHit, ImportPreview, ImportWarning, ImportedServer};
