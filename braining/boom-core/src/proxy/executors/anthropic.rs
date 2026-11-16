//! Anthropic executor (API key + Claude OAuth).
//!
//! Builds `/v1/messages` URLs. Auth policy (9Router-style):
//! - OAuth access token → `Authorization: Bearer`
//! - API key → `x-api-key`
//!
//! Responsibility: **execution policy**. Wire format lives in
//! `providers/anthropic.rs`.

use std::time::Duration;

use serde_json::Value;

use super::{BaseExecutor, ExecutorCredentials};
use crate::providers::{anthropic::AnthropicClient, ChatRequest, ChatResponse, ProviderError};

pub struct AnthropicExecutor {
    /// `"anthropic"` or `"claude-oauth"`.
    provider_id: &'static str,
    base_urls: Vec<String>,
    default_model: String,
}

impl AnthropicExecutor {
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

    fn helper(&self, model: &str) -> Result<AnthropicClient, ProviderError> {
        let base = self.base_urls.first().cloned().unwrap_or_default();
        AnthropicClient::new(base, None, model.to_string(), Duration::from_secs(30))
    }
}

#[async_trait::async_trait]
impl BaseExecutor for AnthropicExecutor {
    fn provider_id(&self) -> &'static str {
        self.provider_id
    }

    fn base_urls(&self) -> Vec<String> {
        self.base_urls.clone()
    }

    fn path(&self, _stream: bool) -> String {
        "/v1/messages".to_string()
    }

    fn build_headers(
        &self,
        creds: &ExecutorCredentials,
        stream: bool,
    ) -> Vec<(String, String)> {
        let mut h = vec![
            ("Content-Type".to_string(), "application/json".to_string()),
            ("anthropic-version".to_string(), "2023-06-01".to_string()),
        ];
        // 9Router: OAuth bearer preferred; API key via x-api-key.
        if let Some(t) = &creds.access_token {
            h.push(("Authorization".to_string(), format!("Bearer {t}")));
            // OAuth beta flags (from 9Router).
            h.push((
                "anthropic-beta".to_string(),
                "oauth-2025-04-20,claude-code-20250219".to_string(),
            ));
        } else if let Some(k) = &creds.api_key {
            h.push(("x-api-key".to_string(), k.clone()));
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
        AnthropicClient::parse_response(body)
    }

    fn default_model(&self) -> &str {
        &self.default_model
    }
}
