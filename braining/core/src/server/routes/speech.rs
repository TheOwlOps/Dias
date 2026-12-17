//! Speech routes — thin HTTP wrappers over the shipped speech
//! tools ([`crate::tools::speech`]), so the desktop composer can
//! dictate and read replies aloud without duplicating the tools'
//! provider gating or their OpenAI-compatible audio calls.
//!
//! * `GET  /api/speech/status` → `{available, provider, reason,
//!   stt: {available, engine, reason, warm, warm_available}}` —
//!   the UI's honest gate:
//!   voice buttons disable themselves with this reason instead of
//!   faking a recording. The top-level fields describe the
//!   provider route (unchanged); `stt` describes transcription
//!   specifically, whose first tier is the keyless local
//!   whisper.cpp engine.
//! * `POST /api/speech/transcribe` `{audio_b64, mime, language?,
//!   engine?}` → the tool's `{text, engine, language, model,
//!   provider}` verbatim. The browser
//!   records webm/opus in memory while the tool API takes a file
//!   path, so the decoded bytes land in a scratch file under
//!   `$DIAS_HOME/audio/` that is removed right after the call.
//! * `POST /api/speech/speak` `{text, voice?, model?}` →
//!   `{audio_b64, mime, model, provider, bytes}`. The tool saves
//!   the MP3 under `$DIAS_HOME/audio/` (its normal artifact); the
//!   route reads it back and returns it base64 for playback.

use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::State;
use axum::http::StatusCode;
use axum::Json;
use base64::Engine;
use serde_json::{json, Value};

use super::super::state::{dias_home_dir, AppState};
use super::super::{ApiError, JsonBody};
use crate::tools::speech;
use crate::tools::{Tool, ToolError};

/// Tool failures as HTTP failures: bad caller input is a 400,
/// everything else (provider gating, provider HTTP errors) is an
/// upstream problem — the same split `routes::browser` uses.
fn tool_error(err: ToolError) -> ApiError {
    match err {
        ToolError::InvalidArgs(_) => ApiError::bad_request(err.to_string()),
        other => ApiError::new(StatusCode::BAD_GATEWAY, other.to_string()),
    }
}

/// The file extension the transcribe tool keys its content type
/// off, for a browser-reported MIME type (parameters stripped).
fn ext_for_mime(mime: &str) -> Option<&'static str> {
    let base = mime
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    match base.as_str() {
        "audio/webm" | "video/webm" => Some("webm"),
        "audio/ogg" => Some("ogg"),
        "audio/mp4" | "audio/m4a" | "audio/x-m4a" => Some("m4a"),
        "audio/mpeg" | "audio/mp3" => Some("mp3"),
        "audio/wav" | "audio/x-wav" | "audio/wave" => Some("wav"),
        _ => None,
    }
}

fn opt_field<'a>(body: &'a Value, name: &str) -> Option<&'a str> {
    body.get(name)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Monotonic per-process sequence for staged clip names: two
/// transcribe calls landing in the same millisecond must never
/// share (and delete) each other's scratch file.
static SCRATCH_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn scratch_clip_name(ts_millis: u128, ext: &str) -> String {
    let seq = SCRATCH_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("transcribe-{ts_millis}-{}-{seq}.{ext}", std::process::id())
}

/// `GET /api/speech/status` → `{available, provider, reason,
/// stt: {available, engine, reason, warm, warm_available}}`.
/// `warm` says a resident whisper server currently holds the
/// model (later transcriptions skip the load); `warm_available`
/// says the warm path exists for the discovered install.
pub async fn status(State(_state): State<AppState>) -> Json<Value> {
    let (available, provider, reason) = speech::speech_availability();
    let (stt_available, stt_engine, stt_reason) = speech::transcribe_availability();
    let (warm_available, warm) = speech::transcribe_warm_state();
    Json(json!({
        "available": available,
        "provider": provider,
        "reason": reason,
        "stt": {
            "available": stt_available,
            "engine": stt_engine,
            "reason": stt_reason,
            "warm": warm,
            "warm_available": warm_available,
        },
    }))
}

/// `POST /api/speech/transcribe` `{audio_b64, mime, language?}`.
pub async fn transcribe(
    State(_state): State<AppState>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    let body = Value::Object(body);
    let audio_b64 = opt_field(&body, "audio_b64")
        .ok_or_else(|| ApiError::bad_request("audio_b64 is required"))?;
    let mime = opt_field(&body, "mime").unwrap_or("audio/webm");
    let ext = ext_for_mime(mime).ok_or_else(|| {
        ApiError::bad_request(format!(
            "unsupported audio mime '{mime}'; expected audio/webm, audio/ogg, \
             audio/mp4, audio/mpeg or audio/wav"
        ))
    })?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(audio_b64)
        .map_err(|e| ApiError::bad_request(format!("audio_b64 is not valid base64: {e}")))?;
    if bytes.is_empty() {
        return Err(ApiError::bad_request("audio_b64 decoded to zero bytes"));
    }

    // The tool API takes a file path: stage the clip under
    // $DIAS_HOME/audio/ and remove it as soon as the call returns
    // (the tool re-checks the 25 MB cap against the real file).
    let dir = dias_home_dir().join("audio");
    std::fs::create_dir_all(&dir).map_err(|e| {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("create audio dir: {e}"),
        )
    })?;
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let path = dir.join(scratch_clip_name(ts, ext));
    std::fs::write(&path, &bytes).map_err(|e| {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("stage audio clip: {e}"),
        )
    })?;

    let mut args = json!({ "path": path.to_string_lossy() });
    if let Some(lang) = opt_field(&body, "language") {
        args["language"] = json!(lang);
    }
    if let Some(engine) = opt_field(&body, "engine") {
        args["engine"] = json!(engine);
    }
    let result = speech::SpeechTranscribe.execute(args).await;
    let _ = std::fs::remove_file(&path);
    Ok(Json(result.map_err(tool_error)?))
}

/// `POST /api/speech/speak` `{text, voice?, model?}` → the MP3 the
/// tool synthesized, base64-encoded for immediate playback.
pub async fn speak(
    State(_state): State<AppState>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    let body = Value::Object(body);
    let text = opt_field(&body, "text")
        .ok_or_else(|| ApiError::bad_request("text is required"))?;
    let mut args = json!({ "text": text });
    if let Some(voice) = opt_field(&body, "voice") {
        args["voice"] = json!(voice);
    }
    if let Some(model) = opt_field(&body, "model") {
        args["model"] = json!(model);
    }
    let result = speech::SpeechSpeak.execute(args).await.map_err(tool_error)?;
    let path = result
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::new(StatusCode::BAD_GATEWAY, "speech tool returned no file path"))?;
    let bytes = std::fs::read(path).map_err(|e| {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("read synthesized audio: {e}"),
        )
    })?;
    Ok(Json(json!({
        "audio_b64": base64::engine::general_purpose::STANDARD.encode(&bytes),
        "mime": "audio/mpeg",
        "bytes": bytes.len(),
        "model": result.get("model").cloned().unwrap_or(Value::Null),
        "provider": result.get("provider").cloned().unwrap_or(Value::Null),
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::Mutex;

    use axum::body::{to_bytes, Body};
    use axum::http::Request;
    use tower::ServiceExt;

    const TEST_TOKEN: &str = "speech-routes-test-token";

    /// RAII guard pointing `$DIAS_HOME` at a fresh temp dir (same
    /// pattern as the browser-route tests).
    static HOME_LOCK: Mutex<()> = Mutex::new(());

    struct TempHome {
        _dir: tempfile::TempDir,
        prev: Option<String>,
        _guard: std::sync::MutexGuard<'static, ()>,
    }

    fn temp_home() -> TempHome {
        let guard = HOME_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let prev = std::env::var("DIAS_HOME").ok();
        std::env::set_var("DIAS_HOME", dir.path());
        TempHome {
            _dir: dir,
            prev,
            _guard: guard,
        }
    }

    impl Drop for TempHome {
        fn drop(&mut self) {
            match &self.prev {
                Some(v) => std::env::set_var("DIAS_HOME", v),
                None => std::env::remove_var("DIAS_HOME"),
            }
        }
    }

    fn test_router() -> axum::Router {
        crate::server::router_with_token(AppState::with_defaults(), TEST_TOKEN.to_string())
    }

    async fn call(router: axum::Router, method: &str, uri: &str, body: &str) -> (StatusCode, String) {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header("authorization", format!("Bearer {TEST_TOKEN}"))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let res = router.oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = to_bytes(res.into_body(), usize::MAX).await.unwrap();
        (status, String::from_utf8_lossy(&bytes).to_string())
    }

    #[test]
    fn scratch_clip_names_are_unique_within_one_millisecond() {
        let a = scratch_clip_name(42, "webm");
        let b = scratch_clip_name(42, "webm");
        assert_ne!(a, b);
        assert!(a.starts_with("transcribe-42-"), "name: {a}");
        assert!(a.ends_with(".webm"), "name: {a}");
    }

    #[tokio::test]
    async fn status_reports_unavailable_without_a_provider() {
        let _home = temp_home();
        let (status, body) = call(test_router(), "GET", "/api/speech/status", "").await;
        assert_eq!(status, StatusCode::OK, "body: {body}");
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["available"], false);
        assert!(v["provider"].is_null());
        let reason = v["reason"].as_str().expect("a reason is given");
        assert!(reason.contains("providers.json"), "reason: {reason}");
    }

    #[tokio::test]
    async fn status_includes_stt_block_with_engine_and_reason() {
        let _home = temp_home();
        let (status, body) = call(test_router(), "GET", "/api/speech/status", "").await;
        assert_eq!(status, StatusCode::OK, "body: {body}");
        let v: Value = serde_json::from_str(&body).unwrap();
        // No whisper install and no provider on this machine image
        // → the stt block reports unavailable with an honest
        // combined reason.
        let stt = &v["stt"];
        assert_eq!(stt["available"], false, "body: {body}");
        assert!(stt["engine"].is_null(), "body: {body}");
        let reason = stt["reason"].as_str().expect("an stt reason is given");
        assert!(reason.contains("providers.json"), "stt reason: {reason}");
        assert!(reason.contains("whisper"), "stt reason names the local tier: {reason}");
        // No whisper install on this machine image → no warm path
        // and nothing resident.
        assert_eq!(stt["warm"], false, "body: {body}");
        assert_eq!(stt["warm_available"], false, "body: {body}");
    }

    #[tokio::test]
    async fn transcribe_forwards_engine_and_rejects_a_bogus_one() {
        let _home = temp_home();
        let b64 = base64::engine::general_purpose::STANDARD.encode(b"fake-webm-bytes");
        let body = format!(
            r#"{{"audio_b64": "{b64}", "mime": "audio/webm", "engine": "bogus"}}"#
        );
        let (status, resp) = call(test_router(), "POST", "/api/speech/transcribe", &body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "body: {resp}");
        assert!(resp.contains("unknown engine"), "body: {resp}");
    }

    #[tokio::test]
    async fn transcribe_validates_input_before_any_provider_work() {
        let _home = temp_home();
        let router = test_router();
        // Missing audio_b64 → 400.
        let (status, body) = call(router.clone(), "POST", "/api/speech/transcribe", "{}").await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "body: {body}");
        assert!(body.contains("audio_b64 is required"), "body: {body}");
        // Unsupported mime → 400.
        let (status, body) = call(
            router.clone(),
            "POST",
            "/api/speech/transcribe",
            r#"{"audio_b64": "AAAA", "mime": "audio/flac"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "body: {body}");
        assert!(body.contains("unsupported audio mime"), "body: {body}");
        // Invalid base64 → 400.
        let (status, body) = call(
            router.clone(),
            "POST",
            "/api/speech/transcribe",
            r#"{"audio_b64": "!!not-base64!!", "mime": "audio/webm"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "body: {body}");
        assert!(body.contains("not valid base64"), "body: {body}");
    }

    #[tokio::test]
    async fn transcribe_without_provider_is_502_and_cleans_up() {
        let home = temp_home();
        // A few bytes of "webm" — content never reaches a provider
        // because none is configured; the tool's gating fires first.
        let b64 = base64::engine::general_purpose::STANDARD.encode(b"fake-webm-bytes");
        let body = format!(r#"{{"audio_b64": "{b64}", "mime": "audio/webm;codecs=opus"}}"#);
        let (status, resp) = call(test_router(), "POST", "/api/speech/transcribe", &body).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY, "body: {resp}");
        assert!(resp.contains("providers.json"), "body: {resp}");
        // The staged scratch file must not linger.
        let audio_dir = home._dir.path().join("audio");
        let leftovers: Vec<_> = std::fs::read_dir(&audio_dir)
            .map(|rd| rd.filter_map(|e| e.ok()).collect())
            .unwrap_or_default();
        assert!(leftovers.is_empty(), "scratch files left behind: {leftovers:?}");
    }

    #[tokio::test]
    async fn speak_validates_text_and_provider() {
        let _home = temp_home();
        let router = test_router();
        // Missing text → 400.
        let (status, body) = call(router.clone(), "POST", "/api/speech/speak", "{}").await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "body: {body}");
        assert!(body.contains("text is required"), "body: {body}");
        // Real text but no provider → the tool's honest 502.
        let (status, body) = call(
            router,
            "POST",
            "/api/speech/speak",
            r#"{"text": "xin chào"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_GATEWAY, "body: {body}");
        assert!(body.contains("providers.json"), "body: {body}");
    }
}
