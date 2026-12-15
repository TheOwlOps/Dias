//! Model-backed structured extraction — the engine behind
//! `web_scrape`'s `json` format.
//!
//! The page is scraped exactly as usual; then ONE model call is
//! asked for a JSON value matching the caller's schema, and the
//! answer is returned ONLY after it validates against that schema
//! in code ([`super::json_schema`]). One repair retry (with the
//! validation errors quoted back) is allowed; after that the tool
//! fails honestly. No configured model → an honest error before
//! any call. Nothing here ever fabricates data: the only JSON out
//! is a validated model answer.
//!
//! The model call runs through the SAME path Auto Review uses:
//! providers.json → [`crate::server::auto_review::effective_pair`]
//! (active provider, its saved/default model) →
//! [`crate::server::defaults::build_single_client`] →
//! `LlmClient::complete`. Tools have no handle on the server's
//! registry, so — exactly like the production reviewer — the
//! client is resolved per call from the file.

use async_trait::async_trait;
use serde_json::Value;

use super::ToolError;

/// Cap on page content fed to the extraction model, in chars. The
/// scrape result itself keeps the caller's own `max_chars`; this
/// cap bounds only the model call's input, and hitting it is
/// disclosed in the result (`input_truncated`).
pub(crate) const MAX_EXTRACTION_INPUT_CHARS: usize = 60_000;

#[derive(Debug)]
pub(crate) struct ExtractionOutcome {
    pub data: Value,
    pub model: String,
    pub attempts: usize,
    pub input_truncated: bool,
}

/// The model half of an extraction, abstracted so the orchestration
/// (parse → validate → one repair retry) is testable without a
/// live provider.
#[async_trait]
pub(crate) trait ExtractionCaller: Send + Sync {
    async fn complete(&self, system: &str, user: &str) -> Result<String, ToolError>;
    fn model_label(&self) -> String;
}

const SYSTEM_PROMPT: &str = "You extract structured data from web page content.\n\
Answer with ONLY a JSON value that conforms to the given JSON Schema — no markdown \
fences, no commentary. Extract only data that is actually in the content: never \
invent values. When the schema allows it, use null (or omit the property) for data \
the page does not contain.";

fn user_prompt(url: &str, schema: &Value, content: &str) -> String {
    format!(
        "URL: {url}\n\nJSON Schema:\n{}\n\nPage content:\n{content}\n\nReturn only the JSON value.",
        serde_json::to_string_pretty(schema).unwrap_or_else(|_| schema.to_string())
    )
}

fn repair_prompt(url: &str, schema: &Value, content: &str, previous: &str, problems: &str) -> String {
    format!(
        "{}\n\nYour previous answer was invalid: {problems}\nPrevious answer:\n{previous}\n\n\
         Return a corrected JSON value only.",
        user_prompt(url, schema, content)
    )
}

/// Parse a JSON value out of a model answer: strip code fences,
/// then take the outermost `{...}` or `[...]` span (the same
/// defensive shape as `auto_review::parse_verdict`).
pub(crate) fn parse_model_json(text: &str) -> Result<Value, String> {
    let stripped = text
        .trim()
        .trim_start_matches("```json")
        .trim_start_matches("```")
        .trim();
    if let Ok(v) = serde_json::from_str::<Value>(stripped) {
        return Ok(v);
    }
    let first_obj = stripped.find('{');
    let first_arr = stripped.find('[');
    let (start, close) = match (first_obj, first_arr) {
        (Some(o), Some(a)) if a < o => (a, ']'),
        (Some(o), _) => (o, '}'),
        (None, Some(a)) => (a, ']'),
        (None, None) => return Err("no JSON value in the model's answer".to_string()),
    };
    let end = stripped
        .rfind(close)
        .ok_or_else(|| "unterminated JSON value in the model's answer".to_string())?;
    if end < start {
        return Err("bad JSON bounds in the model's answer".to_string());
    }
    serde_json::from_str::<Value>(&stripped[start..=end])
        .map_err(|e| format!("invalid JSON in the model's answer: {e}"))
}

/// Run one extraction: prompt → parse → validate, with exactly one
/// repair retry. Transport failures from the caller propagate
/// immediately (retrying a dead provider with a repair prompt
/// would not help); only parse/validation failures earn the retry.
pub(crate) async fn extract_json(
    url: &str,
    content: &str,
    schema: &Value,
    caller: &dyn ExtractionCaller,
) -> Result<ExtractionOutcome, ToolError> {
    super::json_schema::check_schema_shape(schema).map_err(ToolError::InvalidArgs)?;

    let input_truncated = content.chars().count() > MAX_EXTRACTION_INPUT_CHARS;
    let content: String = content.chars().take(MAX_EXTRACTION_INPUT_CHARS).collect();
    let content = content.as_str();

    let first = caller.complete(SYSTEM_PROMPT, &user_prompt(url, schema, content)).await?;
    let problems = match parse_model_json(&first) {
        Ok(value) => {
            let errors = super::json_schema::validate(&value, schema);
            if errors.is_empty() {
                return Ok(ExtractionOutcome {
                    data: value,
                    model: caller.model_label(),
                    attempts: 1,
                    input_truncated,
                });
            }
            errors.join("; ")
        }
        Err(e) => e,
    };

    let second = caller
        .complete(SYSTEM_PROMPT, &repair_prompt(url, schema, content, &first, &problems))
        .await?;
    let value = parse_model_json(&second).map_err(|e| {
        ToolError::Other(format!(
            "web_scrape json extraction failed: the model's answer was invalid ({problems}) \
             and the repair attempt was not valid JSON either ({e}). No data was returned \
             rather than unvalidated output."
        ))
    })?;
    let errors = super::json_schema::validate(&value, schema);
    if !errors.is_empty() {
        return Err(ToolError::Other(format!(
            "web_scrape json extraction failed: the model's answer did not validate against \
             the schema after one repair retry: {}. No data was returned rather than \
             unvalidated output.",
            errors.join("; ")
        )));
    }
    Ok(ExtractionOutcome {
        data: value,
        model: caller.model_label(),
        attempts: 2,
        input_truncated,
    })
}

#[derive(Debug)]
pub(crate) struct SummaryOutcome {
    pub summary: String,
    pub model: String,
    pub input_truncated: bool,
}

const SUMMARY_SYSTEM_PROMPT: &str = "You summarize web page content faithfully and concisely.\n\
Write a short summary (at most five sentences) of what the page actually says, in the \
page's own language. Cover the main points only: no commentary, no preamble like \"This \
page is about\", no information that is not in the content. If the content is a product \
or listing page, name the item, its price and its key terms when present.";

fn summary_user_prompt(url: &str, content: &str) -> String {
    format!("URL: {url}\n\nPage content:\n{content}\n\nSummarize this page.")
}

/// Run one summarization: a single model call over the scraped
/// content, through the same caller as [`extract_json`] (and
/// therefore the same configured-provider path). An empty model
/// answer is an honest error, never an empty "summary". The input
/// cap and its disclosure match extraction's.
pub(crate) async fn summarize_text(
    url: &str,
    content: &str,
    caller: &dyn ExtractionCaller,
) -> Result<SummaryOutcome, ToolError> {
    let input_truncated = content.chars().count() > MAX_EXTRACTION_INPUT_CHARS;
    let content: String = content.chars().take(MAX_EXTRACTION_INPUT_CHARS).collect();

    let raw = caller
        .complete(SUMMARY_SYSTEM_PROMPT, &summary_user_prompt(url, &content))
        .await?;
    let summary = raw.trim().to_string();
    if summary.is_empty() {
        return Err(ToolError::Other(format!(
            "web_scrape summarize failed: the model ({}) returned an empty summary. \
             No summary was attached rather than an empty one.",
            caller.model_label()
        )));
    }
    Ok(SummaryOutcome {
        summary,
        model: caller.model_label(),
        input_truncated,
    })
}

// ---------------------------------------------------------------------------
// Production caller: the Auto Review model path
// ---------------------------------------------------------------------------

/// An extraction caller backed by the installation's configured
/// provider — resolved exactly the way the production Auto Review
/// reviewer resolves its client.
pub(crate) struct ProviderExtractionCaller {
    client: Box<dyn crate::providers::LlmClient>,
    model: String,
    label: String,
}

pub(crate) fn provider_caller() -> Result<ProviderExtractionCaller, ToolError> {
    let providers_path = crate::server::state::dias_home_dir().join("providers.json");
    let raw = std::fs::read_to_string(&providers_path).map_err(|e| {
        ToolError::Other(format!(
            "web_scrape json extraction needs a configured model, but providers.json cannot \
             be read at {}: {e} (save a provider in Settings → Providers)",
            providers_path.display()
        ))
    })?;
    let doc: Value = serde_json::from_str(&raw).map_err(|e| {
        ToolError::Other(format!("providers.json is not valid JSON: {e}"))
    })?;
    // No per-feature override: the default Auto Review config makes
    // effective_pair resolve the active provider + its model.
    let cfg = crate::server::auto_review::AutoReviewConfig::default();
    let (provider, _model) = crate::server::auto_review::effective_pair(&providers_path, &cfg);
    let provider = provider.ok_or_else(|| {
        ToolError::Other(
            "web_scrape json extraction needs a configured model: no active provider is set \
             in providers.json (Settings → Providers)"
                .to_string(),
        )
    })?;
    let (client, model_used, _effort) =
        crate::server::defaults::build_single_client(&doc, &provider, None).map_err(|e| {
            ToolError::Other(format!(
                "web_scrape json extraction cannot build a model client for provider \
                 '{provider}': {e}"
            ))
        })?;
    Ok(ProviderExtractionCaller {
        client,
        model: model_used.clone(),
        label: format!("{provider}/{model_used}"),
    })
}

#[async_trait]
impl ExtractionCaller for ProviderExtractionCaller {
    async fn complete(&self, system: &str, user: &str) -> Result<String, ToolError> {
        let req = crate::providers::ChatRequest {
            model: self.model.clone(),
            messages: vec![
                crate::providers::Message::system(system.to_string()),
                crate::providers::Message::user(user.to_string()),
            ],
            max_tokens: Some(4096),
            temperature: Some(0.0),
            tools: None,
            effort: None,
            system_cache_boundary: None,
            cache_key: None,
        };
        let resp = self
            .client
            .complete(&req)
            .await
            .map_err(|e| ToolError::Other(format!("extraction model call failed: {e}")))?;
        Ok(resp.content)
    }

    fn model_label(&self) -> String {
        self.label.clone()
    }
}

#[cfg(test)]
#[path = "extract_tests.rs"]
mod tests;
