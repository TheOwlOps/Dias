//! `speech_speak` / `speech_transcribe` — text-to-speech and
//! speech-to-text through the ACTIVE provider's OpenAI-compatible
//! audio endpoints (`POST {base_url}/audio/speech`,
//! `POST {base_url}/audio/transcriptions`).
//!
//! Honest gating: only API-key providers that speak the OpenAI
//! dialect (OpenAI, xAI, DeepSeek, Custom —
//! `ProviderKind::is_openai_compatible() && needs_key()`) expose
//! these endpoints. OAuth/subscription kinds (Codex, Claude OAuth,
//! Gemini OAuth, Antigravity) authenticate with a subscription
//! token, not an API key, and their backends have no `/audio/*`
//! surface; Anthropic/Google API-key endpoints are not
//! OpenAI-shaped; stock Ollama serves no audio endpoints at all.
//! For all of those this module returns a clear error instead of
//! faking a call or silently switching providers.
//!
//! Failure handling is status-aware: 401/403 surface as an
//! authentication error naming the provider and where to fix the
//! key, 429 as a rate-limit error (with `Retry-After` when sent).
//! Audio bytes are capped in both directions — uploads over 25 MB
//! are refused from file metadata before being read, and speech
//! responses are streamed under a 25 MB cap and refused past it
//! rather than buffered whole. The API key travels only in the
//! `Authorization` header; no error or result produced here
//! contains it.
//!
//! The active-provider entry is read from `$BOOM_HOME/providers.json`
//! with the same document shape and field semantics the server uses
//! (`server::defaults::build_single_client`): `{"active", "providers":
//! {id: {"api_key","model","base_url"}}}` — a small local read in the
//! style of [`super::image::google_api_key`], because tools have no
//! handle on the server's provider registry. Base-URL resolution
//! reuses [`crate::providers::ProviderConfig::resolved_base_url`].

use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use serde_json::Value;

use crate::providers::{ProviderConfig, ProviderKind};
use crate::server::state::boom_home_dir;
use super::{opt_str, req_str, schema_of, Tool, ToolError};

/// OpenAI's TTS input cap (characters, not bytes).
const MAX_TTS_CHARS: usize = 4096;
/// Whisper-style upload cap: 25 MB.
const MAX_AUDIO_BYTES: usize = 25 * 1024 * 1024;
/// Cap on a `/audio/speech` response body: a well-formed MP3 for the
/// 4096-char input cap is far smaller than this; anything bigger is
/// a misbehaving (or hostile) endpoint, and the body is refused
/// instead of being buffered whole and written to disk.
const MAX_TTS_RESPONSE_BYTES: usize = 25 * 1024 * 1024;
const REQUEST_TIMEOUT_SECS: u64 = 120;
const DEFAULT_TTS_MODEL: &str = "tts-1";
const DEFAULT_STT_MODEL: &str = "whisper-1";
const DEFAULT_VOICE: &str = "alloy";

/// The active provider resolved for audio use.
struct AudioProvider {
    id: String,
    base_url: String,
    api_key: String,
}

/// Read providers.json and resolve the active provider for audio,
/// applying the gating described in the module docs.
fn resolve_audio_provider() -> Result<AudioProvider, ToolError> {
    let path = boom_home_dir().join("providers.json");
    let raw = std::fs::read_to_string(&path).map_err(|e| {
        ToolError::Other(format!(
            "cannot read providers.json at {}: {e} (save a provider in Settings → Providers)",
            path.display()
        ))
    })?;
    let doc: Value = serde_json::from_str(&raw)
        .map_err(|e| ToolError::Other(format!("providers.json is not valid JSON: {e}")))?;
    let active = doc
        .get("active")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            ToolError::Other(
                "no active provider set in providers.json (save a provider in Settings → Providers)"
                    .to_string(),
            )
        })?;
    let kind = ProviderKind::from_id(active).map_err(|_| {
        ToolError::Other(format!(
            "active provider '{active}' in providers.json is not a known provider id"
        ))
    })?;
    if !(kind.is_openai_compatible() && kind.needs_key()) {
        return Err(ToolError::Other(format!(
            "the active provider '{active}' does not expose OpenAI-compatible audio endpoints \
             (/audio/speech, /audio/transcriptions), so speech tools cannot run on it. \
             Switch the active provider in Settings → Providers to an API-key provider \
             (e.g. 'openai', or a 'custom' OpenAI-compatible endpoint)"
        )));
    }
    let entry = doc
        .get("providers")
        .and_then(|p| p.get(active))
        .ok_or_else(|| {
            ToolError::Other(format!(
                "provider '{active}' has no entry in providers.json"
            ))
        })?;
    let field = |key: &str| {
        entry
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string()
    };
    let api_key = field("api_key");
    if api_key.is_empty() {
        return Err(ToolError::Other(format!(
            "provider '{active}' has no API key saved in providers.json; \
             add one in Settings → Providers to use speech tools"
        )));
    }
    // Reuse the providers module's own base-URL resolution (saved
    // override, else the kind's default) instead of duplicating it.
    let mut cfg = ProviderConfig::new(active, field("model")).with_api_key(api_key.clone());
    let saved_base = field("base_url");
    if !saved_base.is_empty() {
        cfg = cfg.with_base_url(saved_base);
    }
    let base_url = cfg.resolved_base_url(kind);
    if base_url.is_empty() {
        return Err(ToolError::Other(format!(
            "provider '{active}' has no base_url saved; set one in Settings → Providers"
        )));
    }
    Ok(AudioProvider {
        id: active.to_string(),
        base_url,
        api_key,
    })
}

/// Availability snapshot for UI surfaces (the desktop composer's
/// voice buttons): whether the speech tools can run right now, the
/// active provider id when they can, and — when they cannot — the
/// same human-readable reason the tools themselves return, so the
/// UI can be honest instead of pretending to record.
pub fn speech_availability() -> (bool, Option<String>, Option<String>) {
    match resolve_audio_provider() {
        Ok(p) => (true, Some(p.id), None),
        Err(e) => (false, None, Some(e.to_string())),
    }
}

fn http_client() -> Result<reqwest::Client, ToolError> {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(REQUEST_TIMEOUT_SECS))
        .build()
        .map_err(|e| ToolError::Other(format!("http client: {e}")))
}

fn map_send_error(e: reqwest::Error, what: &str) -> ToolError {
    if e.is_timeout() {
        ToolError::Timeout(REQUEST_TIMEOUT_SECS)
    } else {
        ToolError::Http(format!("{what}: {e}"))
    }
}

/// Truncate an error body for display (never contains our API key —
/// it is the provider's own error text).
fn body_snippet(text: &str) -> String {
    text.chars().take(300).collect()
}

fn header_str(res: &reqwest::Response, name: &str) -> Option<String> {
    res.headers()
        .get(name)?
        .to_str()
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Map a non-success status to a clear, condition-specific error:
/// 401/403 name the credential problem and where to fix it, 429
/// names the rate limit (surfacing `Retry-After` when the provider
/// sends one), everything else keeps a generic form. Every variant
/// carries the provider id and a snippet of the provider's own error
/// body — never our API key, which travels only in the
/// `Authorization` header.
fn map_status_error(
    what: &str,
    provider_id: &str,
    status: reqwest::StatusCode,
    retry_after: Option<&str>,
    body: &str,
) -> ToolError {
    let snippet = body_snippet(body);
    match status.as_u16() {
        401 | 403 => ToolError::Http(format!(
            "{what} failed: authentication rejected by provider '{provider_id}' \
             (HTTP {status}) — check the API key saved for this provider in \
             Settings → Providers: {snippet}"
        )),
        429 => {
            let wait = retry_after
                .map(|s| format!("; the provider asks to retry after {s}s"))
                .unwrap_or_default();
            ToolError::Http(format!(
                "{what} failed: rate limited by provider '{provider_id}' \
                 (HTTP 429){wait}: {snippet}"
            ))
        }
        _ => ToolError::Http(format!(
            "{what} failed ({status}) via provider '{provider_id}': {snippet}"
        )),
    }
}

/// Read a response body under a hard size cap. A declared
/// `Content-Length` over the cap is refused up front; otherwise the
/// body is streamed chunk by chunk and aborted the moment the cap
/// is exceeded — the bytes are never fully buffered past the cap
/// and nothing is written anywhere by this helper.
async fn read_body_capped(
    res: &mut reqwest::Response,
    cap: usize,
    what: &str,
) -> Result<Vec<u8>, ToolError> {
    if let Some(len) = res.content_length() {
        if len > cap as u64 {
            return Err(ToolError::Other(format!(
                "{what} response declares {len} bytes, over the {cap}-byte audio cap; \
                 refusing to download it"
            )));
        }
    }
    let mut out = Vec::new();
    while let Some(chunk) = res
        .chunk()
        .await
        .map_err(|e| ToolError::Http(format!("{what} response body: {e}")))?
    {
        if out.len() + chunk.len() > cap {
            return Err(ToolError::Other(format!(
                "{what} response exceeded the {cap}-byte audio cap; \
                 refusing to save it"
            )));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

pub struct SpeechSpeak;

#[async_trait]
impl Tool for SpeechSpeak {
    fn name(&self) -> &str {
        "speech_speak"
    }
    fn description(&self) -> &str {
        "Convert text to speech (MP3) via the active provider's OpenAI-compatible \
         /audio/speech endpoint and save the audio to a local file; returns the \
         file path. Max 4096 characters of text. Only works when the active \
         provider is an API-key OpenAI-compatible one (openai/xai/deepseek/custom); \
         OAuth providers (Codex, Claude, Gemini, Antigravity) have no audio \
         endpoints and this tool will say so."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("text", "string", "Text to speak (max 4096 characters)"),
                (
                    "output_path",
                    "string",
                    "Where to save the MP3 (default $BOOM_HOME/audio/speech-<ts>.mp3)",
                ),
                ("voice", "string", "Voice name (default alloy)"),
                ("model", "string", "TTS model (default tts-1)"),
            ],
            &["text"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let text = req_str(&args, "text")?;
        let chars = text.chars().count();
        if chars > MAX_TTS_CHARS {
            return Err(ToolError::InvalidArgs(format!(
                "text is {chars} characters; the speech endpoint accepts at most {MAX_TTS_CHARS}"
            )));
        }
        if text.trim().is_empty() {
            return Err(ToolError::InvalidArgs("text must not be empty".to_string()));
        }
        let model = opt_str(&args, "model", DEFAULT_TTS_MODEL).to_string();
        let voice = opt_str(&args, "voice", DEFAULT_VOICE).to_string();
        let provider = resolve_audio_provider()?;

        let client = http_client()?;
        let url = format!("{}/audio/speech", provider.base_url);
        let body = serde_json::json!({
            "model": model,
            "input": text,
            "voice": voice,
            "response_format": "mp3",
        });
        let mut res = client
            .post(&url)
            .bearer_auth(&provider.api_key)
            .json(&body)
            .send()
            .await
            .map_err(|e| map_send_error(e, "speech request"))?;
        if !res.status().is_success() {
            let status = res.status();
            let retry_after = header_str(&res, "retry-after");
            let text = res.text().await.unwrap_or_default();
            return Err(map_status_error(
                "speech synthesis",
                &provider.id,
                status,
                retry_after.as_deref(),
                &text,
            ));
        }
        let bytes = read_body_capped(&mut res, MAX_TTS_RESPONSE_BYTES, "speech").await?;
        if bytes.is_empty() {
            return Err(ToolError::Other(
                "the speech endpoint returned no audio bytes".to_string(),
            ));
        }

        let out_path = match args.get("output_path").and_then(Value::as_str) {
            Some(p) if !p.trim().is_empty() => std::path::PathBuf::from(p),
            _ => {
                let dir = boom_home_dir().join("audio");
                let ts = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_millis())
                    .unwrap_or(0);
                dir.join(format!("speech-{ts}.mp3"))
            }
        };
        if let Some(parent) = out_path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|e| {
                    ToolError::Other(format!("create audio output dir: {e}"))
                })?;
            }
        }
        std::fs::write(&out_path, &bytes)
            .map_err(|e| ToolError::Other(format!("save speech audio: {e}")))?;
        Ok(serde_json::json!({
            "path": out_path.to_string_lossy(),
            "bytes": bytes.len(),
            "model": model,
            "provider": provider.id,
        }))
    }
}

/// MIME type for a supported audio extension (lowercase, no dot).
fn audio_content_type(ext: &str) -> Option<&'static str> {
    match ext {
        "mp3" => Some("audio/mpeg"),
        "wav" => Some("audio/wav"),
        "m4a" => Some("audio/mp4"),
        "webm" => Some("audio/webm"),
        "ogg" => Some("audio/ogg"),
        _ => None,
    }
}

/// Build a `multipart/form-data` body by hand (the codebase's
/// precedent is `connectors::gdrive::build_multipart_body`; reqwest's
/// `multipart` feature is not enabled). Text fields first, then the
/// file part, so simple parsers see `model` before the payload.
fn build_transcription_body(
    boundary: &str,
    model: &str,
    language: Option<&str>,
    file_name: &str,
    content_type: &str,
    file_bytes: &[u8],
) -> Vec<u8> {
    let mut body = Vec::with_capacity(file_bytes.len() + 512);
    let text_field = |body: &mut Vec<u8>, name: &str, value: &str| {
        body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        body.extend_from_slice(
            format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n").as_bytes(),
        );
        body.extend_from_slice(value.as_bytes());
        body.extend_from_slice(b"\r\n");
    };
    text_field(&mut body, "model", model);
    if let Some(lang) = language {
        text_field(&mut body, "language", lang);
    }
    text_field(&mut body, "response_format", "json");
    body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    body.extend_from_slice(
        format!(
            "Content-Disposition: form-data; name=\"file\"; filename=\"{file_name}\"\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(format!("Content-Type: {content_type}\r\n\r\n").as_bytes());
    body.extend_from_slice(file_bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    body
}

pub struct SpeechTranscribe;

#[async_trait]
impl Tool for SpeechTranscribe {
    fn name(&self) -> &str {
        "speech_transcribe"
    }
    fn description(&self) -> &str {
        "Transcribe a local audio file (mp3/wav/m4a/webm/ogg, max 25 MB) to text \
         via the active provider's OpenAI-compatible /audio/transcriptions \
         endpoint; returns the transcript text. Only works when the active \
         provider is an API-key OpenAI-compatible one (openai/xai/deepseek/custom); \
         OAuth providers (Codex, Claude, Gemini, Antigravity) have no audio \
         endpoints and this tool will say so."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("path", "string", "Local audio file (mp3/wav/m4a/webm/ogg)"),
                ("model", "string", "Transcription model (default whisper-1)"),
                (
                    "language",
                    "string",
                    "Optional ISO-639-1 language hint (e.g. 'vi', 'en')",
                ),
            ],
            &["path"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let path = req_str(&args, "path")?;
        let model = opt_str(&args, "model", DEFAULT_STT_MODEL).to_string();
        let language = args
            .get("language")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let file_path = std::path::PathBuf::from(&path);
        let ext = file_path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let content_type = audio_content_type(&ext).ok_or_else(|| {
            ToolError::InvalidArgs(format!(
                "unsupported audio extension '{ext}' for '{path}'; expected one of mp3/wav/m4a/webm/ogg"
            ))
        })?;
        if !file_path.exists() {
            return Err(ToolError::NotFound(format!("audio file '{path}'")));
        }
        // Refuse oversized files from metadata BEFORE reading: the
        // cap exists to keep huge files out of memory, which a
        // read-then-check order would defeat.
        let size = std::fs::metadata(&file_path)
            .map_err(|e| ToolError::Other(format!("stat audio file '{path}': {e}")))?
            .len();
        if size > MAX_AUDIO_BYTES as u64 {
            return Err(ToolError::InvalidArgs(format!(
                "audio file is {size} bytes; the transcription endpoint accepts at most {MAX_AUDIO_BYTES}"
            )));
        }
        let bytes = std::fs::read(&file_path)
            .map_err(|e| ToolError::Other(format!("read audio file '{path}': {e}")))?;
        if bytes.len() > MAX_AUDIO_BYTES {
            return Err(ToolError::InvalidArgs(format!(
                "audio file is {} bytes; the transcription endpoint accepts at most {MAX_AUDIO_BYTES}",
                bytes.len()
            )));
        }
        let provider = resolve_audio_provider()?;

        let file_name = file_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("audio.mp3")
            .replace('"', "_");
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let boundary = format!("boom-speech-{ts:x}");
        let body = build_transcription_body(
            &boundary,
            &model,
            language,
            &file_name,
            content_type,
            &bytes,
        );

        let client = http_client()?;
        let url = format!("{}/audio/transcriptions", provider.base_url);
        let res = client
            .post(&url)
            .bearer_auth(&provider.api_key)
            .header(
                "Content-Type",
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(body)
            .send()
            .await
            .map_err(|e| map_send_error(e, "transcription request"))?;
        if !res.status().is_success() {
            let status = res.status();
            let retry_after = header_str(&res, "retry-after");
            let text = res.text().await.unwrap_or_default();
            return Err(map_status_error(
                "transcription",
                &provider.id,
                status,
                retry_after.as_deref(),
                &text,
            ));
        }
        let payload: Value = res
            .json()
            .await
            .map_err(|e| ToolError::Other(format!("transcription response parse: {e}")))?;
        let text = payload
            .get("text")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                ToolError::Other(
                    "the transcription response had no 'text' field".to_string(),
                )
            })?;
        Ok(serde_json::json!({
            "text": text,
            "model": model,
            "provider": provider.id,
        }))
    }
}

#[cfg(test)]
#[path = "speech_tests.rs"]
mod tests;
