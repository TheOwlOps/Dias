//! `analyze_image` — let a bot actually LOOK at an image mid-task.
//!
//! Chat attachments only cover images the USER pasted into the chat.
//! While working, a bot constantly meets images it cannot see: a
//! screenshot it just took, a file on disk, a picture on a web page, the
//! output of `generate_image` it should verify. This tool loads the
//! image (local path or http(s) URL), sends it to the turn's own LLM as
//! a vision message — through the same wiring-installed factory
//! `deep_research` uses — and returns the model's analysis as text.
//!
//! If the current model/provider has no vision support, the completion
//! fails and the tool says so plainly (with the remedy) instead of
//! inventing a description.

use async_trait::async_trait;
use base64::Engine;
use serde_json::{json, Value};

use super::research::complete_with_messages;
use super::{opt_str, req_str, schema_of, ssrf_check_url, Tool, ToolError};
use crate::harness::types::{Message, MessageImage};

/// Same per-image cap the chat attachment path enforces (~8 MB).
const MAX_IMAGE_BYTES: usize = 8 * 1024 * 1024;

const DEFAULT_QUESTION: &str = "Describe this image in detail: what it shows, all readable \
text transcribed exactly, and anything notable, unusual or wrong.";

/// Detect an image MIME type from magic bytes, falling back to the
/// file extension when the bytes carry no known signature.
pub(crate) fn detect_image_mime(bytes: &[u8], hint_ext: Option<&str>) -> Option<&'static str> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        return Some("image/png");
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some("image/jpeg");
    }
    if bytes.starts_with(b"GIF8") {
        return Some("image/gif");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    match hint_ext.map(|e| e.to_lowercase()).as_deref() {
        Some("png") => Some("image/png"),
        Some("jpg") | Some("jpeg") => Some("image/jpeg"),
        Some("gif") => Some("image/gif"),
        Some("webp") => Some("image/webp"),
        _ => None,
    }
}

static VISION_HTTP: std::sync::LazyLock<reqwest::Client> = std::sync::LazyLock::new(|| {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .user_agent("Dias/1.0 (analyze_image)")
        .redirect(reqwest::redirect::Policy::limited(5))
        .build()
        .expect("vision reqwest client")
});

/// Load image bytes from a local path or an http(s) URL. Returns the
/// bytes plus an extension hint for MIME detection.
async fn load_image(source: &str) -> Result<(Vec<u8>, Option<String>), ToolError> {
    if source.starts_with("http://") || source.starts_with("https://") {
        ssrf_check_url(source).await?;
        let resp = VISION_HTTP
            .get(source)
            .send()
            .await
            .map_err(|e| ToolError::Other(format!("image download failed: {e}")))?;
        if !resp.status().is_success() {
            return Err(ToolError::Http(format!(
                "image download returned status {}",
                resp.status()
            )));
        }
        if let Some(len) = resp.content_length() {
            if len as usize > MAX_IMAGE_BYTES {
                return Err(ToolError::InvalidArgs(format!(
                    "image is too large ({len} bytes, max {MAX_IMAGE_BYTES})"
                )));
            }
        }
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| ToolError::Other(format!("image download failed: {e}")))?;
        let ext = source
            .split(['?', '#'])
            .next()
            .and_then(|p| p.rsplit('.').next())
            .filter(|e| e.len() <= 5)
            .map(|e| e.to_string());
        Ok((bytes.to_vec(), ext))
    } else {
        let path = std::path::Path::new(source);
        let bytes = std::fs::read(path).map_err(|e| {
            ToolError::NotFound(format!("cannot read image '{source}': {e}"))
        })?;
        let ext = path
            .extension()
            .map(|e| e.to_string_lossy().to_string());
        Ok((bytes, ext))
    }
}

/// Send raw image bytes to the turn's vision model and return its text
/// analysis. Shared by `analyze_image` and `browser_screenshot` so both
/// fail identically when the active model lacks vision support.
pub(crate) async fn analyze_image_bytes(
    bytes: &[u8],
    mime: &str,
    question: &str,
) -> Result<String, ToolError> {
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err(ToolError::InvalidArgs(format!(
            "image is too large ({} bytes, max {MAX_IMAGE_BYTES})",
            bytes.len()
        )));
    }
    let msg = Message {
        role: "user".to_string(),
        content: question.to_string(),
        tool_calls: None,
        tool_call_id: None,
        cache_boundary: None,
        images: vec![MessageImage {
            mime: mime.to_string(),
            data_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
        }],
    };
    complete_with_messages(&[msg]).await.ok_or_else(|| {
        ToolError::Other(
            "vision analysis could not run: either this turn has no wired LLM, or the current \
             model/provider rejected the image (it may not support vision). Switch the \
             provider/model to a vision-capable one and try again."
                .to_string(),
        )
    })
}

pub struct AnalyzeImage;

#[async_trait]
impl Tool for AnalyzeImage {
    fn name(&self) -> &str {
        "analyze_image"
    }
    fn description(&self) -> &str {
        "Look at an image and describe/analyze it: loads an image from a local file path or an \
         http(s) URL and asks the current vision model about it, returning a text analysis. Use \
         whenever you need to SEE an image mid-task — a screenshot you took, a file on disk, a \
         picture from the web, or output of `generate_image` you should verify — and when the \
         user refers to an image by path or link. Do NOT use when the user already attached the \
         image to this conversation (attached images are already visible to you). To CREATE an \
         image use `generate_image`. The current model must support vision; if it does not, this \
         tool reports that instead of guessing."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("source", "string", "Local image file path or http(s) image URL (png/jpeg/webp/gif, max ~8MB)"),
                ("question", "string", "What to look for in the image (default: full description + exact transcription of any text)"),
            ],
            &["source"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let source = req_str(&args, "source")?;
        let question = opt_str(&args, "question", DEFAULT_QUESTION);
        let (bytes, ext) = load_image(source.trim()).await?;
        let mime = detect_image_mime(&bytes, ext.as_deref()).ok_or_else(|| {
            ToolError::InvalidArgs(
                "source is not a supported image (png, jpeg, webp or gif)".to_string(),
            )
        })?;
        let analysis = analyze_image_bytes(&bytes, mime, question).await?;
        Ok(json!({
            "ok": true,
            "source": source,
            "mime": mime,
            "analysis": analysis,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_mime_from_magic_bytes() {
        assert_eq!(detect_image_mime(&[0x89, b'P', b'N', b'G', 0x0D], None), Some("image/png"));
        assert_eq!(detect_image_mime(&[0xFF, 0xD8, 0xFF, 0xE0], None), Some("image/jpeg"));
        assert_eq!(detect_image_mime(b"GIF89a....", None), Some("image/gif"));
        let webp: &[u8] = b"RIFF\x24\x00\x00\x00WEBPVP8 ";
        assert_eq!(detect_image_mime(webp, None), Some("image/webp"));
        assert_eq!(detect_image_mime(b"plain text", None), None);
    }

    #[test]
    fn detect_mime_falls_back_to_extension() {
        assert_eq!(detect_image_mime(b"\x00\x01", Some("JPG")), Some("image/jpeg"));
        assert_eq!(detect_image_mime(b"\x00\x01", Some("bmp")), None);
    }
}
