//! Speech tools: `speech_speak` (text-to-speech), `speech_voices`
//! (voice discovery) and `speech_transcribe` (speech-to-text).
//!
//! `speech_speak` is multi-engine, free-first — Dias is open
//! source, so the default path needs no API key and no paid
//! service:
//!
//! - **edge** (primary): Microsoft Edge's read-aloud neural TTS,
//!   implemented directly in [`edge`] — free, no key, online.
//!   Vietnamese is first-class (vi-VN HoaiMy/NamMinh; Vietnamese
//!   text gets a Vietnamese voice automatically).
//! - **piper**: local Piper neural models, used only when a piper
//!   binary + `.onnx` models are discovered on the machine
//!   ([`piper`]); nothing is ever downloaded.
//! - **native**: the machine's own offline voice — Windows SAPI,
//!   macOS `say`, Linux espeak-ng/espeak ([`native`]).
//! - **provider**: the original route below — the ACTIVE
//!   provider's OpenAI-compatible `POST {base_url}/audio/speech`.
//!
//! `engine: "auto"` (the default) tries edge → piper → native →
//! provider and, when every tier fails, returns one error naming
//! each tier's failure — no engine ever fakes audio: synthesized
//! bytes are validated as real audio before they are saved.
//!
//! Text length: one call speaks at most 4096 characters for every
//! engine (the provider endpoint's own cap, kept as the uniform
//! contract); Edge texts are chunked internally at sentence
//! boundaries under that cap and concatenated into one mp3.
//! Longer content is split by the caller into multiple calls.
//!
//! The provider route's gating is unchanged: only API-key
//! providers that speak the OpenAI dialect (OpenAI, xAI, DeepSeek,
//! Custom — `ProviderKind::is_openai_compatible() && needs_key()`)
//! expose `/audio/*` endpoints. OAuth/subscription kinds (Codex,
//! Claude OAuth, Gemini OAuth, Antigravity) authenticate with a
//! subscription token, not an API key, and their backends have no
//! `/audio/*` surface; Anthropic/Google API-key endpoints are not
//! OpenAI-shaped; stock Ollama serves no audio endpoints at all.
//! For all of those the provider route returns a clear error
//! instead of faking a call or silently switching providers.
//!
//! `speech_transcribe` is multi-engine, free-first like
//! `speech_speak`:
//!
//! - **whisper** (primary): local whisper.cpp ([`whisper`]) —
//!   keyless and offline, used only when a `whisper-cli` binary
//!   and a `ggml-*.bin` model are discovered on the machine;
//!   nothing is ever downloaded. When a `whisper-server` binary
//!   is discovered too, a resident server keeps the model
//!   loaded between requests ([`whisper_server`]); warm
//!   failures fall back to spawning the CLI per request.
//! - **provider**: the active provider's OpenAI-compatible
//!   `POST {base_url}/audio/transcriptions` (the original route).
//!
//! `engine: "auto"` (the default) tries whisper, then provider,
//! and when both tiers fail returns one error naming each tier's
//! failure plus how to fix it. Every transcribe result carries
//! `text`, `engine` (`"whisper"` | `"provider"`) and `language`
//! (the detected language, else the caller's hint, else null).
//! The `model`/`provider` fields keep their meaning per tier:
//! on the provider tier they are the requested STT model and the
//! provider id; on the whisper tier `model` is the ggml model
//! FILE name (e.g. `ggml-base.bin`) and `provider` is
//! `"whisper.cpp (local)"`.
//!
//! Failure handling on the provider route is status-aware:
//! 401/403 surface as an authentication error naming the provider
//! and where to fix the key, 429 as a rate-limit error (with
//! `Retry-After` when sent). Audio bytes are capped in both
//! directions — uploads over 25 MB are refused from file metadata
//! before being read, and speech responses are streamed under a
//! 25 MB cap and refused past it rather than buffered whole. The
//! API key travels only in the `Authorization` header; no error
//! or result produced here contains it.
//!
//! The active-provider entry is read from `$DIAS_HOME/providers.json`
//! with the same document shape and field semantics the server uses
//! (`server::defaults::build_single_client`): `{"active", "providers":
//! {id: {"api_key","model","base_url"}}}` — a small local read in the
//! style of [`super::image::google_api_key`], because tools have no
//! handle on the server's provider registry. Base-URL resolution
//! reuses [`crate::providers::ProviderConfig::resolved_base_url`].

pub mod edge;
pub mod native;
pub mod piper;
pub mod whisper;
pub mod whisper_server;

use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use serde_json::Value;

use crate::providers::{ProviderConfig, ProviderKind};
use crate::server::state::dias_home_dir;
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
    let path = dias_home_dir().join("providers.json");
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

/// Availability snapshot for `speech_transcribe` specifically
/// (the `stt` field of `GET /api/speech/status`): whether
/// transcription can run right now, on which engine (`"whisper"`
/// when a local whisper.cpp install is discovered, else
/// `"provider"` when the provider route resolves), and — when it
/// cannot — one combined honest reason naming both tiers.
/// `speech_availability` above is unchanged: it still describes
/// the provider route the speak path gates on.
pub fn transcribe_availability() -> (bool, Option<String>, Option<String>) {
    if whisper::discover().is_some() {
        return (true, Some("whisper".to_string()), None);
    }
    match resolve_audio_provider() {
        Ok(_) => (true, Some("provider".to_string()), None),
        Err(e) => (
            false,
            None,
            Some(format!(
                "no speech-to-text engine is available — {}; provider: {e}",
                whisper::missing_message()
            )),
        ),
    }
}

/// Warm-state snapshot for `speech_transcribe` (the `warm` /
/// `warm_available` fields of the status route's `stt` block):
/// whether the warm whisper path exists for the discovered
/// install (a `whisper-server` binary is discovered and the
/// kill switch is off) and whether a resident server currently
/// holds the model. Lets a surface say honestly that a first
/// transcription pays the model load while later ones do not.
pub fn transcribe_warm_state() -> (bool, bool) {
    let available = match whisper::discover() {
        Some(install) => whisper_server::warm_available(&install),
        None => false,
    };
    (available, whisper_server::is_resident())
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

// ---------------------------------------------------------------------------
// Engine plumbing shared by speech_speak / speech_voices
// ---------------------------------------------------------------------------

/// Local engines (Piper + OS native) can be switched off with
/// `DIAS_TTS_LOCAL_DISABLE=1` — used by tests for determinism and
/// available to users who only want online engines.
fn local_engines_disabled() -> bool {
    std::env::var("DIAS_TTS_LOCAL_DISABLE")
        .map(|v| v.trim() == "1")
        .unwrap_or(false)
}

/// `$DIAS_HOME/audio/speech-<ts>.<ext>` — the default output path
/// shape every engine shares (extension per engine).
fn default_output_path(ext: &str) -> std::path::PathBuf {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    dias_home_dir().join("audio").join(format!("speech-{ts}.{ext}"))
}

fn resolve_output_path(explicit: Option<&str>, ext: &str) -> std::path::PathBuf {
    match explicit {
        Some(p) if !p.trim().is_empty() => std::path::PathBuf::from(p),
        _ => default_output_path(ext),
    }
}

fn ensure_parent_dir(path: &std::path::Path) -> Result<(), ToolError> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|e| ToolError::Other(format!("create audio output dir: {e}")))?;
        }
    }
    Ok(())
}

fn save_audio_file(path: &std::path::Path, bytes: &[u8]) -> Result<(), ToolError> {
    ensure_parent_dir(path)?;
    std::fs::write(path, bytes)
        .map_err(|e| ToolError::Other(format!("save speech audio: {e}")))
}

fn round1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

/// Why Piper is unavailable, in one sentence (used by the tool
/// error, the `auto` failure list, and `speech_voices` alike).
const PIPER_NOT_INSTALLED: &str = "piper is not installed: no piper binary with a voice model \
    (.onnx) found under $DIAS_HOME/bin, $DIAS_HOME/piper-voices, $DIAS_HOME/piper or PATH \
    (Dias does not download piper or models automatically)";

const LOCAL_DISABLED: &str = "local engines are disabled (DIAS_TTS_LOCAL_DISABLE=1)";

/// The original provider route, preserved: POST the active
/// API-key provider's `/audio/speech` and save the mp3. Used for
/// `engine: "provider"` and as the last tier of `auto`.
async fn speak_via_provider(
    text: &str,
    model: &str,
    voice: &str,
    output_path: Option<&str>,
) -> Result<Value, ToolError> {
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
        let body_text = res.text().await.unwrap_or_default();
        return Err(map_status_error(
            "speech synthesis",
            &provider.id,
            status,
            retry_after.as_deref(),
            &body_text,
        ));
    }
    let bytes = read_body_capped(&mut res, MAX_TTS_RESPONSE_BYTES, "speech").await?;
    if bytes.is_empty() {
        return Err(ToolError::Other(
            "the speech endpoint returned no audio bytes".to_string(),
        ));
    }
    let out_path = resolve_output_path(output_path, "mp3");
    save_audio_file(&out_path, &bytes)?;
    Ok(serde_json::json!({
        "path": out_path.to_string_lossy(),
        "bytes": bytes.len(),
        "engine": "provider",
        "voice": voice,
        "model": model,
        "provider": provider.id,
    }))
}

fn validate_edge_rate(rate: Option<&str>) -> Result<String, ToolError> {
    let r = rate.map(str::trim).filter(|s| !s.is_empty()).unwrap_or("+0%");
    let num = r.strip_suffix('%').ok_or_else(|| {
        ToolError::InvalidArgs(format!("rate '{r}' must look like '+20%' or '-10%'"))
    })?;
    let v: f64 = num.parse().map_err(|_| {
        ToolError::InvalidArgs(format!("rate '{r}' must look like '+20%' or '-10%'"))
    })?;
    if !(-90.0..=200.0).contains(&v) {
        return Err(ToolError::InvalidArgs(format!(
            "rate {v}% is out of range (-90%..=+200%)"
        )));
    }
    Ok(r.to_string())
}

fn validate_edge_pitch(pitch: Option<&str>) -> Result<String, ToolError> {
    let p = pitch.map(str::trim).filter(|s| !s.is_empty()).unwrap_or("+0Hz");
    for suffix in ["Hz", "st"] {
        if let Some(num) = p.strip_suffix(suffix) {
            let bad = || {
                ToolError::InvalidArgs(format!(
                    "pitch '{p}' must look like '+10Hz' or '-2st'"
                ))
            };
            let v: f64 = num.parse().map_err(|_| bad())?;
            let limit = if suffix == "Hz" { 200.0 } else { 24.0 };
            if !(-limit..=limit).contains(&v) {
                return Err(ToolError::InvalidArgs(format!(
                    "pitch {v}{suffix} is out of range"
                )));
            }
            return Ok(p.to_string());
        }
    }
    Err(ToolError::InvalidArgs(format!(
        "pitch '{p}' must look like '+10Hz' or '-2st'"
    )))
}

/// Microsoft Edge neural TTS (free, no key) — see [`edge`].
async fn speak_via_edge(
    text: &str,
    voice: Option<&str>,
    language: Option<&str>,
    rate: Option<&str>,
    pitch: Option<&str>,
    output_path: Option<&str>,
) -> Result<Value, ToolError> {
    let rate = validate_edge_rate(rate)?;
    let pitch = validate_edge_pitch(pitch)?;
    let outcome = edge::speak_edge(text, voice, language, &rate, &pitch).await?;
    let out_path = resolve_output_path(output_path, "mp3");
    save_audio_file(&out_path, &outcome.bytes)?;
    Ok(serde_json::json!({
        "path": out_path.to_string_lossy(),
        "bytes": outcome.bytes.len(),
        "engine": "edge",
        "voice": outcome.voice,
        "duration_secs": round1(edge::mp3_duration_secs(outcome.bytes.len())),
    }))
}

/// Offline OS-native TTS — see [`native`].
async fn speak_via_native(
    text: &str,
    voice: Option<&str>,
    language: Option<&str>,
    rate: Option<&str>,
    output_path: Option<&str>,
) -> Result<Value, ToolError> {
    if local_engines_disabled() {
        return Err(ToolError::Other(format!(
            "the native TTS engine cannot run: {LOCAL_DISABLED}"
        )));
    }
    let engine = native::probe_os_engine()
        .ok_or_else(|| ToolError::Other(native::no_engine_message()))?;
    let rate_pct = native::parse_rate_percent(rate)?;
    // Voice semantics per engine: SAPI / `say` take an installed
    // voice NAME (passed verbatim); espeak takes a voice/language
    // CODE — derived from the language param, an Edge-style
    // voice's locale prefix ("vi-VN-…" → "vi"), or Vietnamese
    // detection on the text.
    let voice_arg: Option<String> = match engine {
        native::OsEngine::Espeak(_) => {
            let from_lang = language.and_then(|l| {
                l.split(['-', '_'])
                    .next()
                    .map(|s| s.to_ascii_lowercase())
                    .filter(|s| !s.is_empty())
            });
            let from_voice = voice.and_then(|v| {
                let mut parts = v.split('-');
                let loc = parts.next().unwrap_or("");
                let region = parts.next().unwrap_or("");
                if loc.len() == 2 && region.len() == 2 {
                    Some(loc.to_ascii_lowercase())
                } else {
                    None
                }
            });
            from_lang.or(from_voice).or_else(|| {
                if edge::detect_vietnamese(text) {
                    Some("vi".to_string())
                } else {
                    None
                }
            })
        }
        _ => voice.map(|v| v.to_string()),
    };
    let out_path = resolve_output_path(output_path, "wav");
    ensure_parent_dir(&out_path)?;
    native::speak_native(engine, text, voice_arg.as_deref(), rate_pct, &out_path).await?;
    let data = std::fs::read(&out_path)
        .map_err(|e| ToolError::Other(format!("read native speech output: {e}")))?;
    let mut result = serde_json::json!({
        "path": out_path.to_string_lossy(),
        "bytes": data.len(),
        "engine": "native",
        "engine_detail": match engine {
            native::OsEngine::Sapi => "Windows SAPI".to_string(),
            native::OsEngine::Say => "macOS say".to_string(),
            native::OsEngine::Espeak(program) => program.to_string(),
        },
        "voice": voice_arg.unwrap_or_else(|| "default".to_string()),
    });
    if let Some(d) = native::wav_duration_secs(&data) {
        result["duration_secs"] = serde_json::json!(round1(d));
    }
    Ok(result)
}

/// Local Piper neural TTS (only when installed) — see [`piper`].
async fn speak_via_piper(
    text: &str,
    voice: Option<&str>,
    language: Option<&str>,
    output_path: Option<&str>,
) -> Result<Value, ToolError> {
    if local_engines_disabled() {
        return Err(ToolError::Other(format!(
            "the piper TTS engine cannot run: {LOCAL_DISABLED}"
        )));
    }
    let install = piper::discover()
        .ok_or_else(|| ToolError::Other(PIPER_NOT_INSTALLED.to_string()))?;
    let lang = language.or_else(|| {
        if edge::detect_vietnamese(text) {
            Some("vi")
        } else {
            None
        }
    });
    let model = piper::pick_model(&install, voice, lang)
        .ok_or_else(|| ToolError::Other("piper has no voice model to speak with".to_string()))?
        .clone();
    let out_path = resolve_output_path(output_path, "wav");
    ensure_parent_dir(&out_path)?;
    piper::speak_piper_to(&install, &model, text, &out_path).await?;
    let data = std::fs::read(&out_path)
        .map_err(|e| ToolError::Other(format!("read piper speech output: {e}")))?;
    let mut result = serde_json::json!({
        "path": out_path.to_string_lossy(),
        "bytes": data.len(),
        "engine": "piper",
        "voice": piper::model_voice_name(&model),
    });
    if let Some(d) = native::wav_duration_secs(&data) {
        result["duration_secs"] = serde_json::json!(round1(d));
    }
    Ok(result)
}

pub struct SpeechSpeak;

#[async_trait]
impl Tool for SpeechSpeak {
    fn name(&self) -> &str {
        "speech_speak"
    }
    fn description(&self) -> &str {
        "Speak text aloud: convert text to speech audio and save it to a local file \
         you can send or reference; returns {path, engine, voice, bytes, duration_secs}. \
         Choose with 'engine' (default 'auto'): 'edge' = Microsoft Edge neural \
         text-to-speech — free, online, NO API key — with natural voices in many \
         languages, Vietnamese first-class (vi-VN HoaiMyNeural / HoaiMy, NamMinhNeural); \
         'native' = the machine's own offline voice (Windows SAPI, macOS say, Linux \
         espeak-ng / espeak); 'piper' = local Piper neural voice models when installed; \
         'provider' = the active provider's OpenAI-compatible /audio/speech endpoint \
         (API-key providers only: openai/xai/deepseek/custom — OAuth providers like \
         Codex, Claude, Gemini, Antigravity have no audio endpoints and this route says \
         so). 'auto' tries edge, then piper, then native, then provider, and reports \
         every engine's failure when none can speak. Vietnamese text automatically gets \
         a Vietnamese voice on the edge, native and piper engines. One call speaks at \
         most 4096 characters — split longer text into calls. Use speech_voices to see \
         which voices exist before choosing one."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("text", "string", "Text to speak (max 4096 characters)"),
                (
                    "engine",
                    "string",
                    "auto (default) | edge | native | piper | provider",
                ),
                (
                    "voice",
                    "string",
                    "Voice: an Edge voice name (e.g. vi-VN-HoaiMyNeural), an OS voice name, a piper model name, or a provider voice (default alloy on provider)",
                ),
                (
                    "language",
                    "string",
                    "Language/locale hint, e.g. 'vi', 'vi-VN', 'en-US'",
                ),
                (
                    "rate",
                    "string",
                    "Speaking rate like '+20%' or '-10%' (edge and native engines)",
                ),
                (
                    "pitch",
                    "string",
                    "Pitch like '+10Hz' or '-2st' (edge engine only)",
                ),
                (
                    "model",
                    "string",
                    "TTS model for the provider engine (default tts-1)",
                ),
                (
                    "output_path",
                    "string",
                    "Where to save the audio (default $DIAS_HOME/audio/speech-<ts>.<mp3|wav>)",
                ),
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
        let engine = opt_str(&args, "engine", "auto").to_ascii_lowercase();
        let voice_arg = args
            .get("voice")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let language = args
            .get("language")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let rate = args.get("rate").and_then(Value::as_str);
        let pitch = args.get("pitch").and_then(Value::as_str);
        let output_path = args.get("output_path").and_then(Value::as_str);
        match engine.as_str() {
            "provider" => {
                let model = opt_str(&args, "model", DEFAULT_TTS_MODEL).to_string();
                let voice = opt_str(&args, "voice", DEFAULT_VOICE).to_string();
                speak_via_provider(&text, &model, &voice, output_path).await
            }
            "edge" => {
                speak_via_edge(&text, voice_arg, language, rate, pitch, output_path).await
            }
            "native" | "os" => {
                speak_via_native(&text, voice_arg, language, rate, output_path).await
            }
            "piper" => speak_via_piper(&text, voice_arg, language, output_path).await,
            "auto" => {
                let mut failures: Vec<String> = Vec::new();
                match speak_via_edge(&text, voice_arg, language, rate, pitch, output_path)
                    .await
                {
                    Ok(v) => return Ok(v),
                    Err(e) => failures.push(format!("edge: {e}")),
                }
                if local_engines_disabled() {
                    failures.push(format!("piper: {LOCAL_DISABLED}"));
                    failures.push(format!("native: {LOCAL_DISABLED}"));
                } else {
                    if piper::discover().is_some() {
                        match speak_via_piper(&text, voice_arg, language, output_path).await
                        {
                            Ok(v) => return Ok(v),
                            Err(e) => failures.push(format!("piper: {e}")),
                        }
                    } else {
                        failures.push(format!("piper: {PIPER_NOT_INSTALLED}"));
                    }
                    if native::probe_os_engine().is_some() {
                        match speak_via_native(&text, voice_arg, language, rate, output_path)
                            .await
                        {
                            Ok(v) => return Ok(v),
                            Err(e) => failures.push(format!("native: {e}")),
                        }
                    } else {
                        failures.push(format!("native: {}", native::no_engine_message()));
                    }
                }
                let model = opt_str(&args, "model", DEFAULT_TTS_MODEL).to_string();
                let voice = opt_str(&args, "voice", DEFAULT_VOICE).to_string();
                match speak_via_provider(&text, &model, &voice, output_path).await {
                    Ok(v) => Ok(v),
                    Err(e) => {
                        failures.push(format!("provider: {e}"));
                        Err(ToolError::Other(format!(
                            "speech_speak could not speak with any engine — {}",
                            failures.join("; ")
                        )))
                    }
                }
            }
            other => Err(ToolError::InvalidArgs(format!(
                "unknown engine '{other}'; use auto, edge, native, piper or provider"
            ))),
        }
    }
}

/// The provider route's known voice set (OpenAI TTS voices).
const PROVIDER_VOICES: &[&str] = &[
    "alloy", "ash", "ballad", "coral", "echo", "fable", "onyx", "nova", "sage", "shimmer",
    "verse",
];

/// Keep a voice when no language filter is set, or when its
/// locale starts with the filter's language subtag (`vi` matches
/// `vi-VN`). Localeless voices (provider set) always pass.
fn locale_matches(locale: &str, filter: Option<&str>) -> bool {
    match filter {
        None => true,
        Some(f) => {
            if locale.is_empty() {
                return true;
            }
            let short = f
                .split(['-', '_'])
                .next()
                .unwrap_or(f)
                .to_ascii_lowercase();
            locale.to_ascii_lowercase().starts_with(&short)
        }
    }
}

/// Locale for a Piper model stem: `vi_VN-…` → `vi-VN`, `en-…` →
/// `en`; `None` when the stem carries no language tag.
fn piper_model_locale(stem: &str) -> Option<String> {
    let first = stem.split('-').next().unwrap_or("");
    let mut parts = first.split('_');
    let lang = parts.next().unwrap_or("");
    if !(2..=3).contains(&lang.len()) || !lang.chars().all(|c| c.is_ascii_alphabetic()) {
        return None;
    }
    match parts.next() {
        Some(region) if region.len() == 2 && region.chars().all(|c| c.is_ascii_alphabetic()) => {
            Some(format!(
                "{}-{}",
                lang.to_ascii_lowercase(),
                region.to_ascii_uppercase()
            ))
        }
        _ => Some(lang.to_ascii_lowercase()),
    }
}

pub struct SpeechVoices;

#[async_trait]
impl Tool for SpeechVoices {
    fn name(&self) -> &str {
        "speech_voices"
    }
    fn description(&self) -> &str {
        "List the voices speech_speak can use, grouped by text-to-speech engine: \
         Microsoft Edge neural voices from the live public voice list (the voice \
         list is cached; every cached voice entry carries its name, locale and \
         gender — includes Vietnamese vi-VN HoaiMyNeural and NamMinhNeural), the \
         machine's offline OS voices (Windows SAPI, macOS say, Linux espeak), \
         local Piper neural models when installed, and the provider voice set. \
         Filter the listed voices with 'language' (e.g. 'vi') and/or 'engine', \
         and pick by gender from each voice's gender field. Every engine entry \
         says whether that engine is available right now, and why not when it \
         isn't — call this before speech_speak when the user asks which voices \
         exist or wants a specific voice, language or gender."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                (
                    "engine",
                    "string",
                    "Only this engine: edge | native | piper | provider (default: all)",
                ),
                (
                    "language",
                    "string",
                    "Only voices for this language/locale, e.g. 'vi', 'vi-VN', 'en'",
                ),
            ],
            &[],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let engine_filter = args
            .get("engine")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        if let Some(e) = &engine_filter {
            if !matches!(e.as_str(), "edge" | "native" | "piper" | "provider") {
                return Err(ToolError::InvalidArgs(format!(
                    "unknown engine '{e}'; use edge, native, piper or provider"
                )));
            }
        }
        let want = |name: &str| {
            engine_filter
                .as_deref()
                .map(|e| e == name)
                .unwrap_or(true)
        };
        let language = args
            .get("language")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let mut engines: Vec<Value> = Vec::new();

        if want("edge") {
            let (voices, live) = edge::edge_voices().await;
            let list: Vec<Value> = voices
                .iter()
                .filter(|v| locale_matches(&v.locale, language))
                .map(|v| {
                    serde_json::json!({
                        "name": v.name,
                        "locale": v.locale,
                        "gender": v.gender,
                    })
                })
                .collect();
            engines.push(serde_json::json!({
                "engine": "edge",
                "available": true,
                "source": if live { "live" } else { "fallback" },
                "voices": list,
            }));
        }
        if want("piper") {
            if local_engines_disabled() {
                engines.push(serde_json::json!({
                    "engine": "piper",
                    "available": false,
                    "note": LOCAL_DISABLED,
                    "voices": [],
                }));
            } else if let Some(install) = piper::discover() {
                let list: Vec<Value> = install
                    .models
                    .iter()
                    .map(|m| {
                        let name = piper::model_voice_name(m);
                        let locale = piper_model_locale(&name);
                        (name, locale)
                    })
                    .filter(|(_, locale)| {
                        locale_matches(locale.as_deref().unwrap_or(""), language)
                    })
                    .map(|(name, locale)| {
                        serde_json::json!({ "name": name, "locale": locale })
                    })
                    .collect();
                engines.push(serde_json::json!({
                    "engine": "piper",
                    "available": true,
                    "voices": list,
                }));
            } else {
                engines.push(serde_json::json!({
                    "engine": "piper",
                    "available": false,
                    "note": PIPER_NOT_INSTALLED,
                    "voices": [],
                }));
            }
        }
        if want("native") {
            if local_engines_disabled() {
                engines.push(serde_json::json!({
                    "engine": "native",
                    "available": false,
                    "note": LOCAL_DISABLED,
                    "voices": [],
                }));
            } else if let Some(engine) = native::probe_os_engine() {
                let (voices, live) = native::enumerate_native_voices(engine).await;
                let list: Vec<Value> = voices
                    .iter()
                    .filter(|v| locale_matches(&v.locale, language))
                    .map(|v| {
                        serde_json::json!({ "name": v.name, "locale": v.locale })
                    })
                    .collect();
                engines.push(serde_json::json!({
                    "engine": "native",
                    "available": true,
                    "engine_detail": match engine {
                        native::OsEngine::Sapi => "Windows SAPI".to_string(),
                        native::OsEngine::Say => "macOS say".to_string(),
                        native::OsEngine::Espeak(program) => program.to_string(),
                    },
                    "source": if live { "os" } else { "defaults" },
                    "voices": list,
                }));
            } else {
                engines.push(serde_json::json!({
                    "engine": "native",
                    "available": false,
                    "note": native::no_engine_message(),
                    "voices": [],
                }));
            }
        }
        if want("provider") {
            let voices: Vec<Value> = PROVIDER_VOICES
                .iter()
                .map(|name| serde_json::json!({ "name": name }))
                .collect();
            match resolve_audio_provider() {
                Ok(p) => engines.push(serde_json::json!({
                    "engine": "provider",
                    "available": true,
                    "provider": p.id,
                    "voices": voices,
                })),
                Err(e) => engines.push(serde_json::json!({
                    "engine": "provider",
                    "available": false,
                    "note": e.to_string(),
                    "voices": voices,
                })),
            }
        }
        Ok(serde_json::json!({ "engines": engines }))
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
    response_format: &str,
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
    text_field(&mut body, "response_format", response_format);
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

/// Local whisper.cpp tier — see [`whisper`]. `model` in the
/// result is the ggml model file name and `provider` is
/// `"whisper.cpp (local)"` (see the module docs).
async fn transcribe_via_whisper(
    install: &whisper::WhisperInstall,
    file_path: &std::path::Path,
    language: Option<&str>,
) -> Result<Value, ToolError> {
    // Dictation goes through the warm pool as a Normal request;
    // the fairness key is the calling bot from the turn context
    // when one is installed (None outside a bot turn).
    let ctx = whisper::TranscribeCtx {
        bot_id: crate::tools::session_scope::context_bot_id(),
        priority: whisper::TranscribePriority::Normal,
    };
    let outcome = whisper::transcribe_ctx(install, file_path, language, &ctx).await?;
    Ok(serde_json::json!({
        "text": outcome.text,
        "engine": "whisper",
        "language": outcome.language,
        "model": install.model_name(),
        "provider": "whisper.cpp (local)",
    }))
}

/// The original provider route: POST the active API-key
/// provider's `/audio/transcriptions`. Asks for `verbose_json`
/// first so the detected `language` comes back; a provider that
/// rejects it with HTTP 400 gets exactly one retry with plain
/// `json`.
async fn transcribe_via_provider(
    file_path: &std::path::Path,
    content_type: &str,
    model: &str,
    language: Option<&str>,
) -> Result<Value, ToolError> {
    let bytes = std::fs::read(file_path).map_err(|e| {
        ToolError::Other(format!(
            "read audio file '{}': {e}",
            file_path.display()
        ))
    })?;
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
    let client = http_client()?;
    let url = format!("{}/audio/transcriptions", provider.base_url);
    for (attempt, response_format) in ["verbose_json", "json"].iter().enumerate() {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let boundary = format!("dias-speech-{ts:x}-{attempt}");
        let body = build_transcription_body(
            &boundary,
            model,
            language,
            response_format,
            &file_name,
            content_type,
            &bytes,
        );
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
            // One retry with plain json when verbose_json is
            // rejected as a bad request.
            if status.as_u16() == 400 && *response_format == "verbose_json" {
                continue;
            }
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
        let detected = payload
            .get("language")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .or_else(|| language.map(|l| l.to_string()));
        return Ok(serde_json::json!({
            "text": text,
            "engine": "provider",
            "language": detected,
            "model": model,
            "provider": provider.id,
        }));
    }
    unreachable!("the transcription attempt loop always returns")
}

pub struct SpeechTranscribe;

#[async_trait]
impl Tool for SpeechTranscribe {
    fn name(&self) -> &str {
        "speech_transcribe"
    }
    fn description(&self) -> &str {
        "Transcribe a local audio file (mp3/wav/m4a/webm/ogg, max 25 MB) to text; \
         returns {text, engine, language, model, provider} where 'language' is the \
         detected language (or your hint, or null). Choose with 'engine' (default \
         'auto'): 'whisper' = local whisper.cpp — free, offline, NO API key — used \
         when a whisper-cli binary and a ggml model are discovered on the machine \
         (Dias never downloads either); 'provider' = the active provider's \
         OpenAI-compatible /audio/transcriptions endpoint (API-key providers only: \
         openai/xai/deepseek/custom — OAuth providers like Codex, Claude, Gemini, \
         Antigravity have no audio endpoints and this route says so). 'auto' tries \
         whisper, then provider, and reports every tier's failure when none can \
         transcribe. Without a 'language' hint the language is auto-detected; \
         Vietnamese works as a first-class language on both tiers."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("path", "string", "Local audio file (mp3/wav/m4a/webm/ogg)"),
                (
                    "engine",
                    "string",
                    "auto (default) | whisper | provider",
                ),
                (
                    "model",
                    "string",
                    "Transcription model for the provider engine (default whisper-1); the whisper engine uses its discovered ggml model file instead",
                ),
                (
                    "language",
                    "string",
                    "Optional ISO-639-1 language hint (e.g. 'vi', 'en'); omit to auto-detect",
                ),
            ],
            &["path"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let path = req_str(&args, "path")?;
        let engine = opt_str(&args, "engine", "auto").to_ascii_lowercase();
        if !matches!(engine.as_str(), "auto" | "whisper" | "provider") {
            return Err(ToolError::InvalidArgs(format!(
                "unknown engine '{engine}'; use auto, whisper or provider"
            )));
        }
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

        match engine.as_str() {
            "provider" => {
                transcribe_via_provider(&file_path, content_type, &model, language).await
            }
            "whisper" => {
                let install = whisper::discover().ok_or_else(|| {
                    ToolError::Other(format!(
                        "speech_transcribe engine 'whisper' cannot run: {}",
                        whisper::missing_message()
                    ))
                })?;
                transcribe_via_whisper(&install, &file_path, language).await
            }
            _ => {
                // auto: whisper (when discovered) → provider, with
                // one combined honest error when both tiers fail.
                let mut failures: Vec<String> = Vec::new();
                if let Some(install) = whisper::discover() {
                    match transcribe_via_whisper(&install, &file_path, language).await {
                        Ok(v) => return Ok(v),
                        Err(e) => failures.push(format!("whisper: {e}")),
                    }
                } else {
                    failures.push(format!("whisper: {}", whisper::missing_message()));
                }
                match transcribe_via_provider(&file_path, content_type, &model, language)
                    .await
                {
                    Ok(v) => Ok(v),
                    Err(e) => {
                        failures.push(format!("provider: {e}"));
                        Err(ToolError::Other(format!(
                            "speech_transcribe could not transcribe with any engine — {}. \
                             To fix one tier: install whisper.cpp (whisper-cli) and place a \
                             ggml-*.bin model in $DIAS_HOME/models/, or save an \
                             OpenAI-compatible provider with an API key in \
                             Settings → Providers (providers.json)",
                            failures.join("; ")
                        )))
                    }
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "speech_tests.rs"]
mod tests;
