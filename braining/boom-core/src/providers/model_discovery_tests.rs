//! Parser tests for model discovery — each provider's models endpoint
//! has its own shape, and the list must reflect the credential's plan
//! (API key vs Plus/Max), so parsing must be exact.

use super::model_discovery::*;
use serde_json::json;

#[test]
fn cache_key_changes_with_base_and_credential() {
    let a = cache_key("custom", "http://localhost:20128/v1", "k1");
    let b = cache_key("custom", "http://localhost:9999/v1", "k1");
    let c = cache_key("custom", "http://localhost:20128/v1", "k2");
    let d = cache_key("openai", "http://localhost:20128/v1", "k1");
    assert_ne!(a, b, "repointing the base must bust the cache");
    assert_ne!(a, c, "rotating the key must bust the cache");
    assert_ne!(a, d, "different providers never share an entry");
    assert_eq!(a, cache_key("custom", "http://localhost:20128/v1", "k1"));
    // The raw credential never appears in the key.
    assert!(!a.contains("k1"));
}

#[test]
fn openai_style_id_list() {
    let v = json!({ "data": [{ "id": "gpt-5.5" }, { "id": "gpt-4o" }, { "id": "gpt-5.5" }] });
    assert_eq!(parse_id_list(&v), vec!["gpt-5.5", "gpt-4o"]);
}

#[test]
fn google_models_strip_prefix_and_filter_to_chat() {
    let v = json!({
        "models": [
            { "name": "models/gemini-3.8-flash", "supportedGenerationMethods": ["generateContent"] },
            { "name": "models/text-embedding-004", "supportedGenerationMethods": ["embedContent"] },
            { "name": "models/gemini-3.1-pro", "supportedGenerationMethods": ["generateContent", "countTokens"] }
        ]
    });
    assert_eq!(
        parse_google_models(&v),
        vec!["gemini-3.8-flash", "gemini-3.1-pro"]
    );
}

#[test]
fn codex_models_accept_objects_strings_and_data_key() {
    let v = json!({ "models": [{ "slug": "gpt-5.5" }, { "id": "gpt-5.4" }, "gpt-5.5-mini"] });
    assert_eq!(
        parse_codex_models(&v),
        vec!["gpt-5.5", "gpt-5.4", "gpt-5.5-mini"]
    );
    let v2 = json!({ "data": [{ "slug": "gpt-5.5" }] });
    assert_eq!(parse_codex_models(&v2), vec!["gpt-5.5"]);
}

#[test]
fn cloudcode_models_are_object_keys() {
    let v = json!({ "models": { "gemini-3.8-flash": {}, "claude-sonnet-5-5": {} } });
    let mut got = parse_cloudcode_models(&v);
    got.sort();
    assert_eq!(got, vec!["claude-sonnet-5-5", "gemini-3.8-flash"]);
}

#[test]
fn empty_shapes_yield_empty_lists() {
    assert!(parse_id_list(&json!({})).is_empty());
    assert!(parse_google_models(&json!({ "models": [] })).is_empty());
    assert!(parse_codex_models(&json!({ "models": [] })).is_empty());
    assert!(parse_cloudcode_models(&json!({ "models": [] })).is_empty());
}
