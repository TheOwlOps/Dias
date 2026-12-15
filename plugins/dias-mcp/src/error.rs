//! The crate's own error type. Variant-for-variant mirror of dias-core's
//! `tools::ToolError` (identical `Display` strings) so error text reaching
//! the model/UI stays byte-identical; dias-core converts once, in its
//! staying adapter (`tools::mcp_adapter`), via `From<McpError>`.

#[derive(Debug, thiserror::Error)]
pub enum McpError {
    #[error("invalid arguments: {0}")]
    InvalidArgs(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("timeout after {0} seconds")]
    Timeout(u64),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("blocked: {0}")]
    Blocked(String),
    #[error("{0}")]
    Other(String),
}
