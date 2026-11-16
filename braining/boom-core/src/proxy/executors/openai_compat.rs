//! OpenAI-compatible executor.
//!
//! Covers: OpenAI, xAI, DeepSeek, Ollama, Custom. Builds `/chat/completions`
//! URLs, bearer auth (OAuth preferred, API key fallback), OpenAI wire format.
//!
//! Responsibility: **execution policy** (URL, headers, transform). The actual
//! HTTP wire format lives in `providers/openai.rs`; this executor delegates
//! to a throwaway client for body building/parsing.

use std::time::Duration;

use serde_json::Value;

use super::{BaseExecutor, ExecutorCredentials};
use crate::providers::{
    openai::OpenAiClient, ChatRequest, ChatResponse, ProviderError, ProviderKind,
};

/// Executor for any OpenAI-compatible provider.
pub struct OpenAiCompatExecutor {
    provider_id: &'static str,
    base_urls: Vec<String>,
    default_model: String,
}

impl OpenAiCompatExecutor {
    pub fn new(
        provider_id: &'static str,
        base_urls: Vec<String>,
        default_model: impl Into<String>,
    ) -> Self {
        Self {
            provider_id,
            base_urls,
            default_model: default_model.into(),
        }
    }

    fn helper(&self, model: &str) -> Result<OpenAiClient, ProviderError> {
        // Throwaway client — only used for its body builder/parser.
        // The executor owns URL selection and headers.
        let base = self.base_urls.first().cloned().unwrap_or_default();
        // Kind is only used for the debug_assert; Custom is the generic fallback.
        let kind = ProviderKind::from_id(self.provider_id).unwrap_or(ProviderKind::Custom);
        OpenAiClient::new(
            base,
            None,
            model.to_string(),
            Duration::from_secs(30),
            kind,
        )
    }
}

#[async_trait::async_trait]
impl BaseExecutor for OpenAiCompatExecutor {
    fn provider_id(&self) -> &'static str {
        self.provider_id
    }

    fn base_urls(&self) -> Vec<String> {
        self.base_urls.clone()
    }

    fn path(&self, _stream: bool) -> String {
        "/chat/completions".to_string()
    }

    fn build_headers(
        &self,
        creds: &ExecutorCredentials,
        stream: bool,
    ) -> Vec<(String, String)> {
        let mut h = vec![("Content-Type".to_string(), "application/json".to_string())];
        // 9Router policy: OAuth bearer preferred, API key fallback.
        if let Some(t) = &creds.access_token {
            h.push(("Authorization".to_string(), format!("Bearer {t}")));
        } else if let Some(k) = &creds.api_key {
            h.push(("Authorization".to_string(), format!("Bearer {k}")));
        }
        if stream {
            h.push(("Accept".to_string(), "text/event-stream".to_string()));
        }
        h
    }

    fn transform_request(&self, req: &ChatRequest, model: &str, stream: bool) -> Value {
        self.helper(model)
            .map(|c| c.build_body(req, model, stream))
            .unwrap_or(Value::Null)
    }

    fn parse_response(&self, body: &Value) -> Result<ChatResponse, ProviderError> {
        OpenAiClient::parse_response(body, self.default_model())
    }

    fn default_model(&self) -> &str {
        &self.default_model
    }
}
