//! Provider executors — 9Router-style execution mechanism.
//!
//! Each provider has an executor that knows how to:
//! - Build the request URL (with fallback across base URLs)
//! - Build auth headers (API key, OAuth bearer, etc.)
//! - Transform Boom's `ChatRequest` into the provider's wire format
//! - Parse the response back into Boom's types
//!
//! Mirrors 9Router's `open-sse/executors/` (`BaseExecutor` + per-provider
//! subclasses). The existing `providers/` clients remain as the low-level
//! HTTP layer; executors add the 9Router semantics (URL fallback, header
//! policies, request normalization) on top.

use serde_json::Value;

use crate::providers::{ChatRequest, ChatResponse, ProviderError};

/// Credentials for one execution.
#[derive(Debug, Clone, Default)]
pub struct ExecutorCredentials {
    pub api_key: Option<String>,
    pub access_token: Option<String>,
    pub base_url: Option<String>,
}

/// Base executor trait — mirrors 9Router's `BaseExecutor`.
#[async_trait::async_trait]
pub trait BaseExecutor: Send + Sync {
    /// Provider id, e.g. `"openai"`.
    fn provider_id(&self) -> &'static str;

    /// Candidate base URLs (tried in order on failure).
    fn base_urls(&self) -> Vec<String>;

    /// Path appended to the base URL.
    fn path(&self, stream: bool) -> String;

    /// Full URL for an attempt.
    fn build_url(&self, stream: bool, url_index: usize) -> String {
        let urls = self.base_urls();
        let base = urls
            .get(url_index)
            .or(urls.first())
            .cloned()
            .unwrap_or_default();
        format!("{}{}", base.trim_end_matches('/'), self.path(stream))
    }

    /// Auth + content headers.
    fn build_headers(
        &self,
        creds: &ExecutorCredentials,
        stream: bool,
    ) -> Vec<(String, String)>;

    /// Boom request → provider wire body.
    fn transform_request(&self, req: &ChatRequest, model: &str, stream: bool) -> Value;

    /// Provider body → Boom response.
    fn parse_response(&self, body: &Value) -> Result<ChatResponse, ProviderError>;

    /// Default model.
    fn default_model(&self) -> &str;

    fn effective_model(&self, req: &ChatRequest) -> String {
        if req.model.trim().is_empty() {
            self.default_model().to_string()
        } else {
            req.model.clone()
        }
    }
}

// Re-export per-provider executors.
pub mod anthropic;
pub mod openai_compat;
