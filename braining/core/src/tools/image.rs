//! `generate_image` — text-to-image via the user's connected
//! Antigravity account (Gemini image models, e.g.
//! `gemini-3.1-flash-image`), falling back to a saved Google API key.
//! The image is saved under `$DIAS_HOME/generated/` and the tool
//! returns its path — no external image service, no extra key.
//!
//! Verified live against Antigravity before this tool was written
//! (a real 780 KB JPEG for a test prompt).

use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use base64::Engine;
use serde_json::Value;

use crate::providers::antigravity;
use crate::server::state::dias_home_dir;
use super::{opt_str, req_str, schema_of, Tool, ToolError};

const DEFAULT_MODEL: &str = "gemini-3.1-flash-image";
const ANTIGRAVITY_ENDPOINT: &str =
    "https://daily-cloudcode-pa.googleapis.com/v1internal:generateContent";

/// Pull the first inline image out of a Gemini-style generateContent
/// response: (mime_type, decoded bytes). Text parts are returned
/// separately as a note by the caller.
pub(crate) fn extract_inline_image(v: &Value) -> Option<(String, Vec<u8>)> {
    let root = v.get("response").unwrap_or(v);
    let parts = root
        .get("candidates")?
        .as_array()?
        .first()?
        .get("content")?
        .get("parts")?
        .as_array()?;
    for part in parts {
        if let Some(inline) = part.get("inlineData").or_else(|| part.get("inline_data")) {
            let data = inline.get("data").and_then(Value::as_str)?;
            let mime = inline
                .get("mimeType")
                .or_else(|| inline.get("mime_type"))
                .and_then(Value::as_str)
                .unwrap_or("image/png")
                .to_string();
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(data.as_bytes())
                .ok()?;
            return Some((mime, bytes));
        }
    }
    None
}

fn extract_text_note(v: &Value) -> Option<String> {
    let root = v.get("response").unwrap_or(v);
    let parts = root
        .get("candidates")?
        .as_array()?
        .first()?
        .get("content")?
        .get("parts")?
        .as_array()?;
    let mut text = String::new();
    for part in parts {
        if let Some(t) = part.get("text").and_then(Value::as_str) {
            text.push_str(t);
        }
    }
    if text.trim().is_empty() {
        None
    } else {
        Some(text.trim().to_string())
    }
}

fn google_api_key() -> Option<String> {
    let path = dias_home_dir().join("providers.json");
    let body = std::fs::read_to_string(path).ok()?;
    let v: Value = serde_json::from_str(&body).ok()?;
    let key = v
        .get("providers")?
        .get("google")?
        .get("api_key")?
        .as_str()?;
    if key.trim().is_empty() {
        None
    } else {
        Some(key.to_string())
    }
}

fn save_image(mime: &str, bytes: &[u8]) -> Result<String, ToolError> {
    let ext = match mime {
        "image/jpeg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        _ => "png",
    };
    let dir = dias_home_dir().join("generated");
    std::fs::create_dir_all(&dir)
        .map_err(|e| ToolError::Other(format!("generated dir: {e}")))?;
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let path = dir.join(format!("img_{ts}.{ext}"));
    std::fs::write(&path, bytes)
        .map_err(|e| ToolError::Other(format!("save image: {e}")))?;
    Ok(path.to_string_lossy().to_string())
}

pub struct GenerateImage;

#[async_trait]
impl Tool for GenerateImage {
    fn name(&self) -> &str {
        "generate_image"
    }
    fn description(&self) -> &str {
        "Generate an image from a text prompt using the user's connected Antigravity \
         account (Gemini image model) — or a saved Google API key when Antigravity is \
         not connected. The image is saved to a local file and its path returned; \
         reference the path when you tell the user about it. Describe the image in \
         detail in the prompt (subject, style, lighting, composition) for best results."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("prompt", "string", "Detailed image description"),
                ("model", "string", "Image model (default gemini-3.1-flash-image)"),
            ],
            &["prompt"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        static IMAGE_HTTP: std::sync::LazyLock<reqwest::Client> = std::sync::LazyLock::new(|| {
            reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(120))
                .build()
                .expect("image reqwest client")
        });
        let prompt = req_str(&args, "prompt")?;
        let model = opt_str(&args, "model", DEFAULT_MODEL);
        let client = &*IMAGE_HTTP;
        let contents = serde_json::json!({
            "contents": [{ "role": "user", "parts": [{ "text": prompt }] }]
        });

        // Path A: Antigravity (the user's connected Google account).
        let mut via = "antigravity";
        let response: Value = match antigravity::valid_access().await {
            Ok((token, project_id)) => {
                let body = serde_json::json!({
                    "model": model,
                    "project": project_id,
                    "request": contents,
                });
                let res = client
                    .post(ANTIGRAVITY_ENDPOINT)
                    .bearer_auth(&token)
                    .header("User-Agent", "antigravity")
                    .json(&body)
                    .send()
                    .await
                    .map_err(|e| ToolError::Http(format!("antigravity image request: {e}")))?;
                if !res.status().is_success() {
                    let status = res.status();
                    let text = res.text().await.unwrap_or_default();
                    return Err(ToolError::Http(format!(
                        "antigravity image generation failed ({status}): {}",
                        text.chars().take(300).collect::<String>()
                    )));
                }
                res.json()
                    .await
                    .map_err(|e| ToolError::Other(format!("image response parse: {e}")))?
            }
            Err(antigravity_err) => {
                // Path B: a saved Google API key.
                let Some(key) = google_api_key() else {
                    return Err(ToolError::Other(format!(
                        "no image provider available: Antigravity is not connected ({antigravity_err}) \
                         and no Google API key is saved. Ask the user to connect Antigravity in \
                         Settings → Providers."
                    )));
                };
                via = "google-api-key";
                let url = format!(
                    "https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent"
                );
                let res = client
                    .post(url)
                    .header("x-goog-api-key", &key)
                    .json(&contents)
                    .send()
                    .await
                    .map_err(|e| ToolError::Http(format!("google image request: {e}")))?;
                if !res.status().is_success() {
                    let status = res.status();
                    let text = res.text().await.unwrap_or_default();
                    return Err(ToolError::Http(format!(
                        "google image generation failed ({status}): {}",
                        text.chars().take(300).collect::<String>()
                    )));
                }
                res.json()
                    .await
                    .map_err(|e| ToolError::Other(format!("image response parse: {e}")))?
            }
        };

        let (mime, bytes) = extract_inline_image(&response).ok_or_else(|| {
            ToolError::Other(
                "the image model returned no image data (it may have refused the prompt)"
                    .to_string(),
            )
        })?;
        let path = save_image(&mime, &bytes)?;
        let mut out = serde_json::json!({
            "path": path,
            "mime_type": mime,
            "bytes": bytes.len(),
            "model": model,
            "via": via,
            "prompt": prompt,
        });
        if let Some(note) = extract_text_note(&response) {
            out["note"] = Value::String(note);
        }
        Ok(out)
    }
}

#[cfg(test)]
#[path = "image_tests.rs"]
mod tests;
