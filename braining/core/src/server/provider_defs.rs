//! Static provider metadata (models, URLs, capabilities).

use super::state::ProviderMeta;

pub(crate) fn provider_defs() -> Vec<ProviderMeta> {
    let def = |id: &str,
               name: &str,
               models: &[&str],
               needs_key: bool,
               default_base_url: &str,
               show_base_url: bool| {
        ProviderMeta {
            id: id.to_string(),
            name: name.to_string(),
            models: models.iter().map(|s| s.to_string()).collect(),
            needs_key,
            default_base_url: default_base_url.to_string(),
            show_base_url,
            allow_custom_model: true,
        }
    };
    vec![
        def("openai", "OpenAI",
            &["gpt-5.5", "gpt-5.4", "gpt-5.5-mini", "gpt-4o", "gpt-4o-mini"],
            true, "https://api.openai.com/v1", false),
        def("anthropic", "Anthropic",
            &["claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-5-5", "claude-fable-5-1"],
            true, "https://api.anthropic.com", false),
        def("google", "Google (Gemini)",
            &["gemini-3.1-pro", "gemini-3.8-flash", "gemini-3.6-flash", "gemini-2.5-flash"],
            true, "https://generativelanguage.googleapis.com", false),
        def("xai", "xAI (Grok)",
            &["grok-4.7", "grok-4.5", "grok-4.3", "grok-4.20", "grok-build-0.1"],
            true, "https://api.x.ai/v1", false),
        def("deepseek", "DeepSeek",
            &["deepseek-chat", "deepseek-reasoner"],
            true, "https://api.deepseek.com/v1", false),
        def("ollama", "Ollama (local)",
            &["llama3.3", "qwen3", "mistral-small3.1", "gemma3"],
            false, "http://localhost:11434/v1", true),
        def("custom", "Custom (OpenAI-compatible)",
            &[], true, "", true),
        def("antigravity", "Antigravity (Google OAuth)",
            &["gemini-3-flash", "gemini-3.8-flash-tiered", "gemini-2.5-flash",
              "gemini-2.5-pro", "claude-sonnet-4-6", "claude-opus-4-6-thinking"],
            false, "https://daily-cloudcode-pa.googleapis.com", false),
        def("claude-oauth", "Claude (OAuth)",
            &["claude-sonnet-5-5", "claude-opus-5-5", "claude-haiku-5-5"],
            false, "https://api.anthropic.com", false),
        def("codex-oauth", "Codex (ChatGPT OAuth)",
            &["gpt-5.5", "gpt-5.4", "gpt-5.5-mini"],
            false, "https://chatgpt.com", false),
        def("gemini-oauth", "Gemini (Google OAuth)",
            &["gemini-3.8-flash", "gemini-3.6-flash", "gemini-3.1-pro"],
            false, "https://cloudcode-pa.googleapis.com", false),
    ]
}

