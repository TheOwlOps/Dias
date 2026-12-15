//! Runtime model discovery — ask the provider which models THIS
//! credential can actually use.
//!
//! A static model list can't be right for everyone: an API key
//! (pay-as-you-go), a ChatGPT Plus subscription and a Claude Max plan
//! all expose DIFFERENT models, and the provider is the only source of
//! truth. Each fetcher below queries the provider's own models
//! endpoint with the saved credential:
//!
//! - OpenAI-compatible (openai/deepseek/xai/custom/ollama):
//!   `GET {base}/models`
//! - Anthropic API key: `GET /v1/models` (x-api-key)
//! - Google API key: `GET /v1beta/models?key=…`
//! - Claude OAuth: `GET /v1/models` (Bearer + oauth beta header)
//! - Codex OAuth: `GET chatgpt.com/backend-api/codex/models` — the
//!   response is plan-scoped (Plus/Pro see different models)
//! - Gemini OAuth / Antigravity: `POST v1internal:fetchAvailableModels`
//!   on the Cloud Code endpoint — also plan-scoped
//!
//! Results are cached in-process for 10 minutes. Any failure surfaces
//! as an error and callers fall back to the static list (labelled as
//! such — never presented as live data).

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::Value;

use super::oauth;
use super::openai::normalize_base_url;
use super::{ProviderError, ProviderKind};

const CACHE_TTL: Duration = Duration::from_secs(600);

fn cache() -> &'static Mutex<HashMap<String, (Instant, Vec<String>)>> {
    static CACHE: OnceLock<Mutex<HashMap<String, (Instant, Vec<String>)>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Cache key for one discovery target. The base URL and credential are
/// part of the identity (hashed — the key itself is never stored):
/// repointing a provider at another gateway or rotating its key must
/// not serve the previous endpoint's model list for the rest of the
/// TTL.
pub(crate) fn cache_key(provider_id: &str, base: &str, api_key: &str) -> String {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    base.hash(&mut h);
    api_key.hash(&mut h);
    format!("{provider_id}#{:x}", h.finish())
}

/// The cached live model list for a provider, when fresh. Entries are
/// stored under a composite key (see [`cache_key`]); bare provider ids
/// resolve against the currently saved `(base_url, api_key)` so
/// repointing a provider or rotating its key never serves the prior
/// endpoint's cached list.
pub fn cached_models(provider_id: &str) -> Option<Vec<String>> {
    let key = if provider_id.contains('#') {
        provider_id.to_string()
    } else {
        let (api_key, saved_base) = saved_entry(provider_id);
        cache_key(provider_id, &saved_base, &api_key)
    };
    let map = cache().lock().ok()?;
    let (at, models) = map.get(&key)?;
    if at.elapsed() < CACHE_TTL && !models.is_empty() {
        Some(models.clone())
    } else {
        None
    }
}

fn store_cache(key: &str, models: &[String]) {
    if let Ok(mut map) = cache().lock() {
        map.insert(key.to_string(), (Instant::now(), models.to_vec()));
    }
}

/// Saved `providers.json` entry fields for a provider (api_key/base_url).
fn saved_entry(provider_id: &str) -> (String, String) {
    let path = crate::server::state::boom_home_dir().join("providers.json");
    let raw = match std::fs::read_to_string(path) {
        Ok(r) => r,
        Err(_) => return (String::new(), String::new()),
    };
    let doc: Value = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(_) => return (String::new(), String::new()),
    };
    let entry = doc
        .get("providers")
        .and_then(|p| p.get(provider_id))
        .cloned()
        .unwrap_or(Value::Null);
    let get = |k: &str| {
        entry
            .get(k)
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string()
    };
    (get("api_key"), get("base_url"))
}

fn http() -> Result<reqwest::Client, ProviderError> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(ProviderError::from_reqwest)
}

async fn get_json(
    client: &reqwest::Client,
    url: &str,
    headers: &[(&str, String)],
) -> Result<Value, ProviderError> {
    let mut req = client.get(url);
    for (k, v) in headers {
        req = req.header(*k, v);
    }
    let res = req.send().await.map_err(ProviderError::from_reqwest)?;
    if !res.status().is_success() {
        let status = res.status().as_u16();
        let body = res.text().await.unwrap_or_default();
        return Err(ProviderError::Api {
            retry_after: None,
            status,
            message: format!("model discovery failed: {}", truncate(&body, 200)),
        });
    }
    res.json()
        .await
        .map_err(|e| ProviderError::Parse(format!("bad models response: {e}")))
}

async fn post_json(
    client: &reqwest::Client,
    url: &str,
    headers: &[(&str, String)],
    body: Value,
) -> Result<Value, ProviderError> {
    let mut req = client.post(url).json(&body);
    for (k, v) in headers {
        req = req.header(*k, v);
    }
    let res = req.send().await.map_err(ProviderError::from_reqwest)?;
    if !res.status().is_success() {
        let status = res.status().as_u16();
        let body = res.text().await.unwrap_or_default();
        return Err(ProviderError::Api {
            retry_after: None,
            status,
            message: format!("model discovery failed: {}", truncate(&body, 200)),
        });
    }
    res.json()
        .await
        .map_err(|e| ProviderError::Parse(format!("bad models response: {e}")))
}

fn truncate(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

fn dedup(models: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for m in models {
        let m = m.trim().to_string();
        if !m.is_empty() && !out.contains(&m) {
            out.push(m);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Response parsers (pure — unit-tested in model_discovery_tests.rs)
// ---------------------------------------------------------------------------

/// OpenAI-style `{data: [{id}]}` (also Anthropic's /v1/models shape).
pub fn parse_id_list(v: &Value) -> Vec<String> {
    let items = v
        .get("data")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    dedup(
        items
            .iter()
            .filter_map(|it| it.get("id").and_then(Value::as_str).map(str::to_string))
            .collect(),
    )
}

/// Google AI Studio `{models: [{name: "models/…", supportedGenerationMethods}]}`.
pub fn parse_google_models(v: &Value) -> Vec<String> {
    let items = v
        .get("models")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    dedup(
        items
            .iter()
            .filter(|it| {
                // Keep only chat-capable models when the field exists.
                match it.get("supportedGenerationMethods") {
                    Some(methods) => methods
                        .as_array()
                        .map(|a| a.iter().any(|m| m.as_str() == Some("generateContent")))
                        .unwrap_or(false),
                    None => true,
                }
            })
            .filter_map(|it| {
                it.get("name")
                    .and_then(Value::as_str)
                    .map(|n| n.strip_prefix("models/").unwrap_or(n).to_string())
            })
            .collect(),
    )
}

/// Codex backend models — plan-scoped. Shapes seen in the wild:
/// `{models: [{slug|id|name}]}` or `{models: ["…"]}` or `{data: [...]}`.
pub fn parse_codex_models(v: &Value) -> Vec<String> {
    let items = v
        .get("models")
        .and_then(Value::as_array)
        .or_else(|| v.get("data").and_then(Value::as_array))
        .cloned()
        .unwrap_or_default();
    dedup(
        items
            .iter()
            .filter_map(|it| {
                if let Some(s) = it.as_str() {
                    return Some(s.to_string());
                }
                it.get("slug")
                    .or_else(|| it.get("id"))
                    .or_else(|| it.get("name"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .collect(),
    )
}

/// Cloud Code `fetchAvailableModels` → `{models: { "<id>": {...} }}`.
pub fn parse_cloudcode_models(v: &Value) -> Vec<String> {
    let obj = match v.get("models").and_then(Value::as_object) {
        Some(o) => o,
        None => return Vec::new(),
    };
    dedup(obj.keys().cloned().collect())
}

// ---------------------------------------------------------------------------
// Discovery entry point
// ---------------------------------------------------------------------------

/// Discover the live model list for a provider using its saved
/// credential. On success the result is cached and returned.
pub async fn discover_models(provider_id: &str) -> Result<Vec<String>, ProviderError> {
    let (api_key, saved_base) = saved_entry(provider_id);
    let key = cache_key(provider_id, &saved_base, &api_key);
    if let Some(cached) = cached_models(&key) {
        return Ok(cached);
    }
    let client = http()?;
    let models = match provider_id {
        "openai" | "deepseek" | "xai" | "custom" | "ollama" => {
            // Same defaults and same base-URL normalization as the
            // chat path (`ProviderKind::default_base_url` +
            // `normalize_base_url`) — discovery and chat must resolve
            // the configured base identically.
            let kind = ProviderKind::from_id(provider_id)?;
            if saved_base.is_empty() && kind == ProviderKind::Custom {
                return Err(ProviderError::MissingKey(
                    "custom provider needs a base_url".to_string(),
                ));
            }
            let raw_base = if saved_base.is_empty() {
                kind.default_base_url()
            } else {
                saved_base.as_str()
            };
            let base = normalize_base_url(raw_base);
            let mut headers = Vec::new();
            if !api_key.is_empty() {
                headers.push(("Authorization", format!("Bearer {api_key}")));
            }
            let v = get_json(&client, &format!("{base}/models"), &headers).await?;
            parse_id_list(&v)
        }
        "anthropic" => {
            if api_key.is_empty() {
                return Err(ProviderError::MissingKey(
                    "anthropic: no API key saved".to_string(),
                ));
            }
            let v = get_json(
                &client,
                "https://api.anthropic.com/v1/models",
                &[
                    ("x-api-key", api_key),
                    ("anthropic-version", "2023-06-01".to_string()),
                ],
            )
            .await?;
            parse_id_list(&v)
        }
        "google" => {
            if api_key.is_empty() {
                return Err(ProviderError::MissingKey(
                    "google: no API key saved".to_string(),
                ));
            }
            let v = get_json(
                &client,
                &format!(
                    "https://generativelanguage.googleapis.com/v1beta/models?key={api_key}"
                ),
                &[],
            )
            .await?;
            parse_google_models(&v)
        }
        "claude-oauth" => {
            let token = oauth::access_token(&super::claude_oauth::CLAUDE_OAUTH_CONFIG).await?;
            let v = get_json(
                &client,
                "https://api.anthropic.com/v1/models",
                &[
                    ("Authorization", format!("Bearer {token}")),
                    ("anthropic-version", "2023-06-01".to_string()),
                    (
                        "anthropic-beta",
                        "oauth-2025-04-20,claude-code-20250219".to_string(),
                    ),
                ],
            )
            .await?;
            parse_id_list(&v)
        }
        "codex-oauth" => {
            let token = oauth::access_token(&super::codex_oauth::CODEX_OAUTH_CONFIG).await?;
            let v = get_json(
                &client,
                "https://chatgpt.com/backend-api/codex/models",
                &[
                    ("Authorization", format!("Bearer {token}")),
                    ("originator", "codex_cli_rs".to_string()),
                    ("User-Agent", "codex_cli_rs/0.50.0".to_string()),
                ],
            )
            .await?;
            parse_codex_models(&v)
        }
        "gemini-oauth" => {
            let token = oauth::access_token(&super::gemini_oauth::GEMINI_OAUTH_CONFIG).await?;
            let v = post_json(
                &client,
                "https://cloudcode-pa.googleapis.com/v1internal:fetchAvailableModels",
                &[
                    ("Authorization", format!("Bearer {token}")),
                    ("User-Agent", "gemini-cli".to_string()),
                ],
                serde_json::json!({ "project": "" }),
            )
            .await?;
            parse_cloudcode_models(&v)
        }
        "antigravity" => {
            let (token, project_id) = super::antigravity::valid_access().await?;
            let v = post_json(
                &client,
                "https://daily-cloudcode-pa.googleapis.com/v1internal:fetchAvailableModels",
                &[
                    ("Authorization", format!("Bearer {token}")),
                    ("User-Agent", "antigravity".to_string()),
                ],
                serde_json::json!({ "project": project_id }),
            )
            .await?;
            parse_cloudcode_models(&v)
        }
        _ => {
            return Err(ProviderError::UnknownProvider(format!(
                "no model discovery for '{provider_id}'"
            )))
        }
    };
    if models.is_empty() {
        return Err(ProviderError::Parse(format!(
            "provider '{provider_id}' returned no usable models"
        )));
    }
    store_cache(&key, &models);
    Ok(models)
}
