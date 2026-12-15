//! Tests for the speech tools: a raw-TCP mock of an OpenAI-compatible
//! audio endpoint + providers.json fixtures in a temp `$DIAS_HOME`.
//! Beyond the happy paths, the scripted mock drives the real tools
//! through the failure shapes a live provider produces — 401/429
//! error mapping, malformed success bodies, oversized audio in both
//! directions — and pins that the API key never appears in any
//! error the tools produce.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::super::test_support::TestRoot;
use super::*;

const FAKE_MP3: &[u8] = b"FAKE-MP3-AUDIO-BYTES";
const FAKE_TRANSCRIPT: &str = "xin chao, day la ban ghi am";

/// RAII guard pointing `$DIAS_HOME` at a fresh temp dir (restored on
/// drop). Only used while the `TestRoot` lock is held, which
/// serializes these tests against the other env-mutating suites —
/// the same arrangement as `tools::fs` tests.
struct TestHome {
    prev: Option<String>,
    _dir: tempfile::TempDir,
    path: PathBuf,
}

impl TestHome {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let prev = std::env::var("DIAS_HOME").ok();
        std::env::set_var("DIAS_HOME", dir.path());
        let path = dir.path().to_path_buf();
        Self {
            prev,
            _dir: dir,
            path,
        }
    }

    fn write_providers(&self, doc: &Value) {
        std::fs::write(
            self.path.join("providers.json"),
            serde_json::to_string(doc).unwrap(),
        )
        .unwrap();
    }
}

impl Drop for TestHome {
    fn drop(&mut self) {
        match &self.prev {
            Some(v) => std::env::set_var("DIAS_HOME", v),
            None => std::env::remove_var("DIAS_HOME"),
        }
    }
}

/// Write a providers.json whose ACTIVE provider is `id`, pointing at
/// the mock with the given API key.
fn providers_doc(id: &str, api_key: &str, base_url: &str) -> Value {
    json!({
        "active": id,
        "providers": {
            id: { "api_key": api_key, "model": "gpt-4o", "base_url": base_url }
        }
    })
}

struct MockAudio {
    base_url: String,
    requests: Arc<Mutex<Vec<String>>>,
    _handle: tokio::task::JoinHandle<()>,
}

/// One scripted response of the mock audio server.
struct Scripted {
    status: u16,
    content_type: &'static str,
    extra_headers: Vec<(String, String)>,
    body: Vec<u8>,
    /// Send no `Content-Length` (body delimited by connection
    /// close) — exercises the client's streaming read path.
    omit_content_length: bool,
}

impl Scripted {
    fn new(status: u16, content_type: &'static str, body: Vec<u8>) -> Self {
        Self {
            status,
            content_type,
            extra_headers: Vec::new(),
            body,
            omit_content_length: false,
        }
    }

    fn header(mut self, name: &str, value: &str) -> Self {
        self.extra_headers.push((name.to_string(), value.to_string()));
        self
    }

    fn no_content_length(mut self) -> Self {
        self.omit_content_length = true;
        self
    }
}

fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        _ => "Status",
    }
}

/// The happy-path behavior the original mock had: fake MP3 for
/// /audio/speech, a JSON transcript for /audio/transcriptions.
fn happy_responder(raw: &str) -> Scripted {
    if raw.contains("/audio/speech") {
        Scripted::new(200, "audio/mpeg", FAKE_MP3.to_vec())
    } else if raw.contains("/audio/transcriptions") {
        Scripted::new(
            200,
            "application/json",
            serde_json::to_vec(&json!({ "text": FAKE_TRANSCRIPT })).unwrap(),
        )
    } else {
        Scripted::new(404, "text/plain", b"not found".to_vec())
    }
}

/// Minimal HTTP/1.1 mock: records each raw request and answers
/// with whatever `responder` scripts for it — mirroring the
/// raw-TcpListener mock in mcp.rs, generalized so error scenarios
/// (401/429/malformed/oversized) can be driven against the REAL
/// tools over a real loopback socket.
async fn start_mock_audio_with<F>(responder: F) -> MockAudio
where
    F: Fn(&str) -> Scripted + Send + Sync + 'static,
{
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock audio server");
    let addr = listener.local_addr().expect("local addr");
    let requests = Arc::new(Mutex::new(Vec::new()));
    let reqs2 = requests.clone();
    let responder = Arc::new(responder);
    let handle = tokio::spawn(async move {
        loop {
            let (mut sock, _) = match listener.accept().await {
                Ok(p) => p,
                Err(_) => break,
            };
            let mut raw: Vec<u8> = Vec::new();
            let mut buf = vec![0u8; 8192];
            let header_end = loop {
                match sock.read(&mut buf).await {
                    Ok(0) | Err(_) => break None,
                    Ok(n) => {
                        raw.extend_from_slice(&buf[..n]);
                        if let Some(p) =
                            raw.windows(4).position(|w| w == b"\r\n\r\n").map(|p| p + 4)
                        {
                            break Some(p);
                        }
                    }
                }
            };
            let Some(hend) = header_end else { continue };
            let head = String::from_utf8_lossy(&raw[..hend]).into_owned();
            let content_len = head
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.trim()
                        .eq_ignore_ascii_case("content-length")
                        .then(|| v.trim().parse::<usize>().ok())
                        .flatten()
                })
                .unwrap_or(0);
            while raw.len() < hend + content_len {
                match sock.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => raw.extend_from_slice(&buf[..n]),
                }
            }
            let raw_text = String::from_utf8_lossy(&raw).into_owned();
            reqs2.lock().unwrap().push(raw_text.clone());
            let r = responder(&raw_text);
            let mut resp = format!(
                "HTTP/1.1 {} {}\r\nContent-Type: {}\r\n",
                r.status,
                reason_phrase(r.status),
                r.content_type
            );
            if !r.omit_content_length {
                resp.push_str(&format!("Content-Length: {}\r\n", r.body.len()));
            }
            for (k, v) in &r.extra_headers {
                resp.push_str(&format!("{k}: {v}\r\n"));
            }
            resp.push_str("Connection: close\r\n\r\n");
            let _ = sock.write_all(resp.as_bytes()).await;
            let _ = sock.write_all(&r.body).await;
        }
    });
    MockAudio {
        base_url: format!("http://{addr}/v1"),
        requests,
        _handle: handle,
    }
}

async fn start_mock_audio() -> MockAudio {
    start_mock_audio_with(happy_responder).await
}

fn recorded(mock: &MockAudio) -> Vec<String> {
    mock.requests.lock().unwrap().clone()
}

#[tokio::test]
async fn speak_writes_mock_audio_and_sends_auth_and_json() {
    let _t = TestRoot::new();
    let home = TestHome::new();
    let mock = start_mock_audio().await;
    home.write_providers(&providers_doc("custom", "test-key-123", &mock.base_url));

    let out = SpeechSpeak
        .execute(json!({ "text": "Hello Dias", "engine": "provider" }))
        .await
        .expect("speak should succeed");
    assert_eq!(out["model"], "tts-1");
    assert_eq!(out["bytes"], FAKE_MP3.len());
    let path = out["path"].as_str().expect("path in result");
    assert!(path.starts_with(home.path.to_string_lossy().as_ref()), "default output lives under DIAS_HOME: {path}");
    assert_eq!(std::fs::read(path).unwrap(), FAKE_MP3);

    let reqs = recorded(&mock);
    assert_eq!(reqs.len(), 1);
    let raw = &reqs[0];
    assert!(raw.starts_with("POST /v1/audio/speech"), "request line: {}", raw.lines().next().unwrap_or(""));
    let lower = raw.to_lowercase();
    assert!(lower.contains("authorization: bearer test-key-123"), "auth header sent");
    assert!(raw.contains("\"input\":\"Hello Dias\""), "JSON body carries the text");
    assert!(raw.contains("\"model\":\"tts-1\""), "JSON body carries the model");
    assert!(raw.contains("\"voice\":\"alloy\""), "JSON body carries the default voice");
}

#[tokio::test]
async fn speak_honors_explicit_output_path() {
    let _t = TestRoot::new();
    let home = TestHome::new();
    let mock = start_mock_audio().await;
    home.write_providers(&providers_doc("openai", "k", &mock.base_url));
    let target = home.path.join("nested").join("out.mp3");
    let out = SpeechSpeak
        .execute(json!({ "text": "hi", "output_path": target.to_string_lossy(), "engine": "provider" }))
        .await
        .expect("speak should succeed");
    assert_eq!(out["path"], target.to_string_lossy().as_ref());
    assert_eq!(std::fs::read(&target).unwrap(), FAKE_MP3);
}

#[tokio::test]
async fn speak_rejects_overlong_text_without_http() {
    let _t = TestRoot::new();
    let home = TestHome::new();
    let mock = start_mock_audio().await;
    home.write_providers(&providers_doc("custom", "k", &mock.base_url));
    let long = "a".repeat(4097);
    let err = SpeechSpeak
        .execute(json!({ "text": long }))
        .await
        .expect_err("overlong text must be refused");
    assert!(err.to_string().contains("4096"), "clear cap error: {err}");
    assert_eq!(recorded(&mock).len(), 0, "no HTTP call for refused input");
}

#[tokio::test]
async fn transcribe_returns_text_and_sends_multipart() {
    let _t = TestRoot::new();
    let home = TestHome::new();
    let mock = start_mock_audio().await;
    home.write_providers(&providers_doc("custom", "test-key-123", &mock.base_url));
    let audio = home.path.join("voice.mp3");
    std::fs::write(&audio, b"FAKE-AUDIO-CONTENT-123").unwrap();

    let out = SpeechTranscribe
        .execute(json!({ "path": audio.to_string_lossy(), "language": "vi" }))
        .await
        .expect("transcribe should succeed");
    assert_eq!(out["text"], FAKE_TRANSCRIPT);
    assert_eq!(out["model"], "whisper-1");

    let reqs = recorded(&mock);
    assert_eq!(reqs.len(), 1);
    let raw = &reqs[0];
    assert!(raw.starts_with("POST /v1/audio/transcriptions"));
    let lower = raw.to_lowercase();
    assert!(lower.contains("authorization: bearer test-key-123"));
    assert!(lower.contains("content-type: multipart/form-data; boundary="), "multipart content type");
    assert!(raw.contains("name=\"model\""), "model form field present");
    assert!(raw.contains("whisper-1"), "model value present");
    assert!(raw.contains("name=\"language\""), "language form field present");
    assert!(raw.contains("name=\"file\"; filename=\"voice.mp3\""), "file part present");
    assert!(raw.contains("FAKE-AUDIO-CONTENT-123"), "file bytes in body");
}

#[tokio::test]
async fn transcribe_rejects_bad_extension_and_missing_file() {
    let _t = TestRoot::new();
    let home = TestHome::new();
    let txt = home.path.join("notes.txt");
    std::fs::write(&txt, b"not audio").unwrap();
    let err = SpeechTranscribe
        .execute(json!({ "path": txt.to_string_lossy() }))
        .await
        .expect_err("txt must be refused");
    assert!(err.to_string().contains("unsupported audio extension"), "{err}");

    let missing = home.path.join("nope.mp3");
    let err = SpeechTranscribe
        .execute(json!({ "path": missing.to_string_lossy() }))
        .await
        .expect_err("missing file must be refused");
    assert!(matches!(err, ToolError::NotFound(_)), "{err}");
}

#[tokio::test]
async fn oauth_and_non_openai_providers_are_gated_without_http() {
    let _t = TestRoot::new();
    let home = TestHome::new();
    let mock = start_mock_audio().await;
    let audio = home.path.join("voice.mp3");
    std::fs::write(&audio, b"FAKE-AUDIO-CONTENT-123").unwrap();

    // OAuth/subscription kind: gated even though the entry points at
    // the mock — no request may leave the process.
    home.write_providers(&providers_doc("codex-oauth", "", &mock.base_url));
    for err in [
        SpeechSpeak
            .execute(json!({ "text": "hi", "engine": "provider" }))
            .await
            .expect_err("codex-oauth must be gated for speak"),
        SpeechTranscribe
            .execute(json!({ "path": audio.to_string_lossy() }))
            .await
            .expect_err("codex-oauth must be gated for transcribe"),
    ] {
        assert!(
            err.to_string().contains("does not expose OpenAI-compatible audio endpoints"),
            "clear gating error: {err}"
        );
    }

    // API-key kind that is NOT OpenAI-compatible: also gated.
    home.write_providers(&providers_doc("anthropic", "some-key", &mock.base_url));
    let err = SpeechSpeak
        .execute(json!({ "text": "hi", "engine": "provider" }))
        .await
        .expect_err("anthropic must be gated");
    assert!(err.to_string().contains("does not expose OpenAI-compatible audio endpoints"), "{err}");

    assert_eq!(recorded(&mock).len(), 0, "gated providers must not produce HTTP calls");
}

#[tokio::test]
async fn missing_providers_file_is_a_clear_error() {
    let _t = TestRoot::new();
    let _home = TestHome::new();
    let err = SpeechSpeak
        .execute(json!({ "text": "hi", "engine": "provider" }))
        .await
        .expect_err("no providers.json must error");
    assert!(err.to_string().contains("providers.json"), "{err}");
}

// ---------------------------------------------------------------------------
// Hardening battery: scripted failure shapes of a live-shaped server.
// Every test uses a distinctive key and asserts it never appears in
// the produced error — the key may only ever travel in the
// Authorization header.
// ---------------------------------------------------------------------------

const LEAK_KEY: &str = "sk-SECRET-do-not-leak-42";

fn openai_error_body(message: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "error": { "message": message, "type": "invalid_request_error", "code": "mock" }
    }))
    .unwrap()
}

#[tokio::test]
async fn speak_401_is_a_clear_auth_error_and_leaks_no_key() {
    let _t = TestRoot::new();
    let home = TestHome::new();
    let mock = start_mock_audio_with(|_| {
        Scripted::new(
            401,
            "application/json",
            openai_error_body("Incorrect API key provided"),
        )
    })
    .await;
    home.write_providers(&providers_doc("custom", LEAK_KEY, &mock.base_url));

    let err = SpeechSpeak
        .execute(json!({ "text": "hi", "engine": "provider" }))
        .await
        .expect_err("401 must fail");
    let msg = err.to_string();
    assert!(matches!(err, ToolError::Http(_)), "{err}");
    assert!(msg.contains("authentication rejected"), "names the condition: {msg}");
    assert!(msg.contains("401"), "names the status: {msg}");
    assert!(msg.contains("'custom'"), "names the provider: {msg}");
    assert!(
        msg.contains("Incorrect API key provided"),
        "keeps the provider's own explanation: {msg}"
    );
    assert!(!msg.contains(LEAK_KEY), "key must never leak into errors: {msg}");
    assert!(
        !home.path.join("audio").exists(),
        "a failed synthesis writes no output file"
    );
}

#[tokio::test]
async fn speak_429_is_a_rate_limit_error_with_retry_after() {
    let _t = TestRoot::new();
    let home = TestHome::new();
    let mock = start_mock_audio_with(|_| {
        Scripted::new(429, "application/json", openai_error_body("Rate limit reached"))
            .header("Retry-After", "7")
    })
    .await;
    home.write_providers(&providers_doc("custom", LEAK_KEY, &mock.base_url));

    let err = SpeechSpeak
        .execute(json!({ "text": "hi", "engine": "provider" }))
        .await
        .expect_err("429 must fail");
    let msg = err.to_string();
    assert!(msg.contains("rate limited"), "names the condition: {msg}");
    assert!(msg.contains("429"), "names the status: {msg}");
    assert!(msg.contains("retry after 7s"), "surfaces Retry-After: {msg}");
    assert!(!msg.contains(LEAK_KEY), "key must never leak into errors: {msg}");
}

#[tokio::test]
async fn transcribe_401_and_429_map_to_the_same_clear_errors() {
    let _t = TestRoot::new();
    let home = TestHome::new();
    let audio = home.path.join("voice.mp3");
    std::fs::write(&audio, b"FAKE-AUDIO").unwrap();

    let mock = start_mock_audio_with(|_| {
        Scripted::new(401, "application/json", openai_error_body("bad key"))
    })
    .await;
    home.write_providers(&providers_doc("custom", LEAK_KEY, &mock.base_url));
    let err = SpeechTranscribe
        .execute(json!({ "path": audio.to_string_lossy() }))
        .await
        .expect_err("401 must fail");
    let msg = err.to_string();
    assert!(msg.contains("authentication rejected"), "{msg}");
    assert!(msg.contains("transcription"), "{msg}");
    assert!(!msg.contains(LEAK_KEY), "{msg}");

    let mock = start_mock_audio_with(|_| {
        Scripted::new(429, "application/json", openai_error_body("slow down"))
    })
    .await;
    home.write_providers(&providers_doc("custom", LEAK_KEY, &mock.base_url));
    let err = SpeechTranscribe
        .execute(json!({ "path": audio.to_string_lossy() }))
        .await
        .expect_err("429 must fail");
    let msg = err.to_string();
    assert!(msg.contains("rate limited"), "{msg}");
    assert!(!msg.contains(LEAK_KEY), "{msg}");
}

#[tokio::test]
async fn transcribe_malformed_success_body_is_a_decode_error() {
    let _t = TestRoot::new();
    let home = TestHome::new();
    let audio = home.path.join("voice.mp3");
    std::fs::write(&audio, b"FAKE-AUDIO").unwrap();

    // 200 with a body that is not JSON at all.
    let mock = start_mock_audio_with(|_| {
        Scripted::new(200, "application/json", b"this is not json{".to_vec())
    })
    .await;
    home.write_providers(&providers_doc("custom", LEAK_KEY, &mock.base_url));
    let err = SpeechTranscribe
        .execute(json!({ "path": audio.to_string_lossy() }))
        .await
        .expect_err("malformed JSON must fail");
    let msg = err.to_string();
    assert!(msg.contains("transcription response parse"), "decode error: {msg}");
    assert!(!msg.contains(LEAK_KEY), "{msg}");

    // 200 with valid JSON but no `text` field.
    let mock = start_mock_audio_with(|_| {
        Scripted::new(
            200,
            "application/json",
            serde_json::to_vec(&json!({ "duration": 1.5 })).unwrap(),
        )
    })
    .await;
    home.write_providers(&providers_doc("custom", LEAK_KEY, &mock.base_url));
    let err = SpeechTranscribe
        .execute(json!({ "path": audio.to_string_lossy() }))
        .await
        .expect_err("missing text field must fail");
    assert!(err.to_string().contains("no 'text' field"), "{err}");
}

#[tokio::test]
async fn speak_oversized_response_is_refused_and_writes_no_file() {
    let _t = TestRoot::new();
    let home = TestHome::new();
    let target = home.path.join("big.mp3");

    // Declared Content-Length over the cap: refused up front.
    let mock = start_mock_audio_with(|_| {
        Scripted::new(200, "audio/mpeg", vec![7u8; MAX_TTS_RESPONSE_BYTES + 1])
    })
    .await;
    home.write_providers(&providers_doc("custom", LEAK_KEY, &mock.base_url));
    let err = SpeechSpeak
        .execute(json!({ "text": "hi", "output_path": target.to_string_lossy(), "engine": "provider" }))
        .await
        .expect_err("oversized declared body must be refused");
    let msg = err.to_string();
    assert!(msg.contains("audio cap"), "{msg}");
    assert!(!msg.contains(LEAK_KEY), "{msg}");
    assert!(!target.exists(), "no file may be written for a refused body");

    // No Content-Length (close-delimited): the streaming read must
    // abort as soon as the running total passes the cap.
    let mock = start_mock_audio_with(|_| {
        Scripted::new(200, "audio/mpeg", vec![7u8; MAX_TTS_RESPONSE_BYTES + 4096])
            .no_content_length()
    })
    .await;
    home.write_providers(&providers_doc("custom", LEAK_KEY, &mock.base_url));
    let err = SpeechSpeak
        .execute(json!({ "text": "hi", "output_path": target.to_string_lossy(), "engine": "provider" }))
        .await
        .expect_err("oversized streamed body must be refused");
    assert!(err.to_string().contains("audio cap"), "{err}");
    assert!(!target.exists(), "no file may be written for a refused body");
}

#[tokio::test]
async fn transcribe_oversized_file_is_refused_before_any_http() {
    let _t = TestRoot::new();
    let home = TestHome::new();
    let mock = start_mock_audio().await;
    home.write_providers(&providers_doc("custom", LEAK_KEY, &mock.base_url));
    // Sparse file: metadata reports cap+1 bytes without writing
    // 25 MB of real data.
    let big = home.path.join("big.mp3");
    let f = std::fs::File::create(&big).unwrap();
    f.set_len((MAX_AUDIO_BYTES + 1) as u64).unwrap();
    drop(f);

    let err = SpeechTranscribe
        .execute(json!({ "path": big.to_string_lossy() }))
        .await
        .expect_err("oversized upload must be refused");
    assert!(matches!(err, ToolError::InvalidArgs(_)), "{err}");
    assert!(err.to_string().contains("at most"), "{err}");
    assert_eq!(recorded(&mock).len(), 0, "no HTTP call for a refused upload");
}

// ---------------------------------------------------------------------------
// Multi-engine dispatch (edge / piper / native / auto) + speech_voices.
// Provider-route tests above pin "engine": "provider" explicitly;
// DEFAULT-engine behavior is what these tests pin.
// ---------------------------------------------------------------------------

/// RAII env guard (same shape as the edge module's tests). Only
/// used while the `TestRoot` lock is held, which serializes
/// against the other env-mutating suites.
struct EnvVar {
    key: &'static str,
    prev: Option<String>,
}

impl EnvVar {
    fn set(key: &'static str, value: &str) -> Self {
        let prev = std::env::var(key).ok();
        std::env::set_var(key, value);
        Self { key, prev }
    }
}

impl Drop for EnvVar {
    fn drop(&mut self) {
        match &self.prev {
            Some(v) => std::env::set_var(self.key, v),
            None => std::env::remove_var(self.key),
        }
    }
}

fn fake_mp3_bytes() -> Vec<u8> {
    let mut v = b"ID3".to_vec();
    v.extend(std::iter::repeat(0x55u8).take(400));
    v
}

/// Scripted Edge WS server for tool-level tests: accepts
/// connections, reads config + SSML, streams one audio frame and
/// turn.end. Returns (port, SSML log).
async fn start_mock_edge_ws() -> (u16, Arc<Mutex<Vec<String>>>) {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let ssmls: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let log = ssmls.clone();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let log = log.clone();
            tokio::spawn(async move {
                let mut ws = match tokio_tungstenite::accept_async(stream).await {
                    Ok(w) => w,
                    Err(_) => return,
                };
                let mut got = 0;
                while got < 2 {
                    match ws.next().await {
                        Some(Ok(Message::Text(t))) => {
                            got += 1;
                            if t.contains("Path:ssml") {
                                log.lock().unwrap().push(t.to_string());
                            }
                        }
                        _ => return,
                    }
                }
                let _ = ws
                    .send(Message::Text(
                        "X-Timestamp:now\r\nPath:turn.start\r\n\r\n".into(),
                    ))
                    .await;
                let header = "Path:audio\r\nContent-Type:audio/mpeg\r\n";
                let payload = fake_mp3_bytes();
                let mut frame = Vec::new();
                frame.extend_from_slice(&(header.len() as u16).to_be_bytes());
                frame.extend_from_slice(header.as_bytes());
                frame.extend_from_slice(&payload);
                let _ = ws.send(Message::Binary(frame.into())).await;
                let _ = ws
                    .send(Message::Text("Path:turn.end\r\n\r\n".into()))
                    .await;
            });
        }
    });
    (port, ssmls)
}

#[tokio::test]
async fn auto_prefers_edge_and_never_calls_provider() {
    let _t = TestRoot::new();
    let home = TestHome::new();
    let (port, ssmls) = start_mock_edge_ws().await;
    let _ws = EnvVar::set(
        "DIAS_EDGE_TTS_WS_URL",
        &format!("ws://127.0.0.1:{port}/edge/v1"),
    );
    let _vl = EnvVar::set("DIAS_EDGE_TTS_VOICES_URL", "http://127.0.0.1:1/voices");
    let _ld = EnvVar::set("DIAS_TTS_LOCAL_DISABLE", "1");
    let mock = start_mock_audio().await;
    home.write_providers(&providers_doc("custom", "test-key", &mock.base_url));

    let out = SpeechSpeak
        .execute(json!({ "text": "Xin chào Dias, hôm nay trời đẹp." }))
        .await
        .expect("auto should speak via edge");
    assert_eq!(out["engine"], "edge");
    assert_eq!(out["voice"], "vi-VN-HoaiMyNeural");
    assert_eq!(out["bytes"], fake_mp3_bytes().len() as u64);
    assert!(
        recorded(&mock).is_empty(),
        "provider must not be called when edge succeeds"
    );
    assert_eq!(ssmls.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn auto_falls_back_to_provider_when_edge_is_down() {
    let _t = TestRoot::new();
    let home = TestHome::new();
    let _ws = EnvVar::set("DIAS_EDGE_TTS_WS_URL", "ws://127.0.0.1:1/edge/v1");
    let _vl = EnvVar::set("DIAS_EDGE_TTS_VOICES_URL", "http://127.0.0.1:1/voices");
    let _ld = EnvVar::set("DIAS_TTS_LOCAL_DISABLE", "1");
    let mock = start_mock_audio().await;
    home.write_providers(&providers_doc("custom", "test-key", &mock.base_url));

    let out = SpeechSpeak
        .execute(json!({ "text": "hello" }))
        .await
        .expect("auto should fall back to the provider route");
    assert_eq!(out["engine"], "provider");
    assert_eq!(out["bytes"], FAKE_MP3.len() as u64);
    assert_eq!(recorded(&mock).len(), 1);
}

#[tokio::test]
async fn explicit_local_engines_report_disabled() {
    let _t = TestRoot::new();
    let _home = TestHome::new();
    let _ld = EnvVar::set("DIAS_TTS_LOCAL_DISABLE", "1");
    for engine in ["native", "piper"] {
        let err = SpeechSpeak
            .execute(json!({ "text": "hi", "engine": engine }))
            .await
            .expect_err("a disabled local engine must error");
        assert!(
            err.to_string().contains("DIAS_TTS_LOCAL_DISABLE"),
            "{engine}: {err}"
        );
    }
}

#[tokio::test]
async fn explicit_edge_unreachable_is_an_error() {
    let _t = TestRoot::new();
    let _home = TestHome::new();
    let _ws = EnvVar::set("DIAS_EDGE_TTS_WS_URL", "ws://127.0.0.1:1/edge/v1");
    let _vl = EnvVar::set("DIAS_EDGE_TTS_VOICES_URL", "http://127.0.0.1:1/voices");
    let err = SpeechSpeak
        .execute(json!({ "text": "hi", "engine": "edge" }))
        .await
        .expect_err("edge down must error");
    assert!(err.to_string().contains("Edge TTS"), "{err}");
}

#[tokio::test]
async fn speak_unknown_engine_is_invalid_args() {
    let _t = TestRoot::new();
    let _home = TestHome::new();
    let err = SpeechSpeak
        .execute(json!({ "text": "hi", "engine": "bogus" }))
        .await
        .expect_err("a bogus engine must error");
    assert!(matches!(err, ToolError::InvalidArgs(_)), "{err}");
}

#[tokio::test]
async fn speech_voices_reports_every_engine_honestly() {
    let _t = TestRoot::new();
    let _home = TestHome::new();
    let _vl = EnvVar::set("DIAS_EDGE_TTS_VOICES_URL", "http://127.0.0.1:1/voices");
    let _ld = EnvVar::set("DIAS_TTS_LOCAL_DISABLE", "1");
    // No providers.json in the temp home: provider unavailable,
    // and that must be reported, not hidden.
    let out = SpeechVoices
        .execute(json!({}))
        .await
        .expect("voices should list");
    let engines = out["engines"].as_array().unwrap();
    assert_eq!(engines.len(), 4);
    let by_name = |n: &str| {
        engines
            .iter()
            .find(|e| e["engine"] == n)
            .unwrap_or_else(|| panic!("engine {n} missing"))
            .clone()
    };
    let edge_e = by_name("edge");
    assert_eq!(edge_e["available"], true);
    let names: Vec<&str> = edge_e["voices"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v["name"].as_str())
        .collect();
    assert!(
        names.contains(&"vi-VN-HoaiMyNeural"),
        "edge voices include HoaiMy: {names:?}"
    );
    assert_eq!(by_name("piper")["available"], false);
    assert_eq!(by_name("native")["available"], false);
    let prov = by_name("provider");
    assert_eq!(prov["available"], false);
    assert!(
        prov["voices"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["name"] == "alloy"),
        "provider voice set is listed even when unavailable"
    );

    // The language filter keeps only matching locales on edge.
    let out = SpeechVoices
        .execute(json!({ "language": "vi" }))
        .await
        .unwrap();
    let edge_e = out["engines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["engine"] == "edge")
        .unwrap()
        .clone();
    assert!(edge_e["voices"].as_array().unwrap().iter().all(|v| {
        v["locale"].as_str().unwrap().starts_with("vi")
    }));
}

// ---------------------------------------------------------------------------
// whisper.cpp STT tier: discovery with a FAKE whisper-cli shell
// script (no real whisper.cpp or model anywhere near these tests),
// the auto engine chain, ffmpeg conversion, and the provider
// verbose_json upgrade.
// ---------------------------------------------------------------------------

#[cfg(unix)]
fn write_executable(path: &std::path::Path, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, body).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path.to_path_buf()
}

/// Fake `whisper-cli` that answers with a canned `-oj` JSON file:
/// language = the `-l` value (`vi` when `auto`), two segments.
#[cfg(unix)]
const FAKE_WHISPER_OK: &str = r#"#!/bin/sh
prefix=""
lang="auto"
infile=""
while [ $# -gt 0 ]; do
  case "$1" in
    -of) prefix="$2"; shift 2 ;;
    -l) lang="$2"; shift 2 ;;
    -f) infile="$2"; shift 2 ;;
    *) shift ;;
  esac
done
if [ -n "$FAKE_WHISPER_SEEN" ]; then echo "$infile" >> "$FAKE_WHISPER_SEEN"; fi
detected="$lang"
if [ "$detected" = "auto" ]; then detected="vi"; fi
printf '{"result":{"language":"%s"},"transcription":[{"text":" Xin chào,"},{"text":" đây là whisper giả"}]}' "$detected" > "${prefix}.json"
exit 0
"#;

#[cfg(unix)]
const FAKE_WHISPER_FAIL: &str = r#"#!/bin/sh
echo "fake whisper exploded" >&2
exit 3
"#;

/// Fake `ffmpeg` that "converts" by copying the `-i` input to the
/// last argument (the output path).
#[cfg(unix)]
const FAKE_FFMPEG: &str = r#"#!/bin/sh
in=""
out=""
prev=""
for a in "$@"; do
  if [ "$prev" = "-i" ]; then in="$a"; fi
  prev="$a"
  out="$a"
done
cp "$in" "$out"
exit 0
"#;

#[cfg(unix)]
fn place_whisper_model(home: &TestHome, name: &str) -> PathBuf {
    let model = home.path.join("models").join(name);
    std::fs::create_dir_all(model.parent().unwrap()).unwrap();
    std::fs::write(&model, b"FAKE-GGML-MODEL").unwrap();
    model
}

#[cfg(unix)]
#[tokio::test]
async fn whisper_discovery_via_env_override_and_dias_home_models() {
    let _t = TestRoot::new();
    let home = TestHome::new();
    let script = write_executable(&home.path.join("fakebin").join("whisper-cli"), FAKE_WHISPER_OK);
    let _bin = EnvVar::set("DIAS_WHISPER_BIN", &script.to_string_lossy());

    // Binary but no model yet → no install.
    assert!(whisper::discover_in(&home.path).is_none());
    // Models land in $DIAS_HOME/models/ → tier order picks medium
    // over tiny.
    place_whisper_model(&home, "ggml-tiny.bin");
    place_whisper_model(&home, "ggml-medium.bin");
    let install = whisper::discover_in(&home.path).expect("binary + model = install");
    assert_eq!(install.binary, script);
    assert_eq!(install.model_name(), "ggml-medium.bin");
    // An explicit model override wins over the directory search.
    let alt = home.path.join("elsewhere").join("ggml-small.bin");
    std::fs::create_dir_all(alt.parent().unwrap()).unwrap();
    std::fs::write(&alt, b"FAKE-GGML").unwrap();
    let _model = EnvVar::set("DIAS_WHISPER_MODEL", &alt.to_string_lossy());
    let install = whisper::discover_in(&home.path).expect("override still discovers");
    assert_eq!(install.model, alt);
}

#[cfg(unix)]
#[tokio::test]
async fn auto_transcribe_prefers_whisper_when_discovered() {
    let _t = TestRoot::new();
    let home = TestHome::new();
    let script = write_executable(&home.path.join("fakebin").join("whisper-cli"), FAKE_WHISPER_OK);
    let _bin = EnvVar::set("DIAS_WHISPER_BIN", &script.to_string_lossy());
    place_whisper_model(&home, "ggml-tiny.bin");
    // No providers.json at all: the whisper tier alone must carry
    // the transcription.
    let audio = home.path.join("voice.wav");
    std::fs::write(&audio, b"FAKE-WAV-BYTES").unwrap();

    let out = SpeechTranscribe
        .execute(json!({ "path": audio.to_string_lossy() }))
        .await
        .expect("auto should transcribe via whisper");
    assert_eq!(out["engine"], "whisper");
    assert_eq!(out["text"], "Xin chào, đây là whisper giả");
    assert_eq!(out["language"], "vi");
    assert_eq!(out["model"], "ggml-tiny.bin");
    assert_eq!(out["provider"], "whisper.cpp (local)");
}

#[cfg(unix)]
#[tokio::test]
async fn whisper_failure_falls_back_to_provider_in_auto() {
    let _t = TestRoot::new();
    let home = TestHome::new();
    let script = write_executable(&home.path.join("fakebin").join("whisper-cli"), FAKE_WHISPER_FAIL);
    let _bin = EnvVar::set("DIAS_WHISPER_BIN", &script.to_string_lossy());
    place_whisper_model(&home, "ggml-tiny.bin");
    let mock = start_mock_audio().await;
    home.write_providers(&providers_doc("custom", "test-key", &mock.base_url));
    // A .wav input keeps the whisper tier away from ffmpeg entirely:
    // the fake whisper-cli itself is the tier failure under test.
    let audio = home.path.join("voice.wav");
    std::fs::write(&audio, b"FAKE-WAV").unwrap();

    let out = SpeechTranscribe
        .execute(json!({ "path": audio.to_string_lossy() }))
        .await
        .expect("auto should fall back to the provider tier");
    assert_eq!(out["engine"], "provider");
    assert_eq!(out["text"], FAKE_TRANSCRIPT);
    assert_eq!(out["model"], "whisper-1");
    assert!(out["language"].is_null(), "no detected language, no hint: {out}");
    let reqs = recorded(&mock);
    assert_eq!(reqs.len(), 1, "one provider attempt (verbose_json succeeds)");
    assert!(reqs[0].contains("verbose_json"), "asks for verbose_json first");
}

#[cfg(unix)]
#[tokio::test]
async fn auto_transcribe_combines_errors_when_both_tiers_fail() {
    let _t = TestRoot::new();
    let home = TestHome::new();
    let script = write_executable(&home.path.join("fakebin").join("whisper-cli"), FAKE_WHISPER_FAIL);
    let _bin = EnvVar::set("DIAS_WHISPER_BIN", &script.to_string_lossy());
    place_whisper_model(&home, "ggml-tiny.bin");
    // No providers.json: the provider tier fails too.
    let audio = home.path.join("voice.wav");
    std::fs::write(&audio, b"FAKE-WAV").unwrap();

    let err = SpeechTranscribe
        .execute(json!({ "path": audio.to_string_lossy() }))
        .await
        .expect_err("both tiers failing must error");
    let msg = err.to_string();
    assert!(msg.contains("whisper"), "names the whisper tier: {msg}");
    assert!(msg.contains("fake whisper exploded"), "keeps the whisper failure: {msg}");
    assert!(msg.contains("provider"), "names the provider tier: {msg}");
    assert!(msg.contains("providers.json"), "keeps the provider failure: {msg}");
    assert!(msg.contains("ggml"), "says how to fix the whisper tier: {msg}");
}

#[tokio::test]
async fn whisper_engine_without_discovery_names_what_is_missing() {
    let _t = TestRoot::new();
    let home = TestHome::new();
    // Authoritative-but-wrong overrides make discovery fail
    // deterministically on any machine.
    let _bin = EnvVar::set("DIAS_WHISPER_BIN", "/nonexistent/whisper-cli");
    let _model = EnvVar::set("DIAS_WHISPER_MODEL", "/nonexistent/ggml-tiny.bin");
    let audio = home.path.join("voice.wav");
    std::fs::write(&audio, b"FAKE-WAV").unwrap();

    let err = SpeechTranscribe
        .execute(json!({ "path": audio.to_string_lossy(), "engine": "whisper" }))
        .await
        .expect_err("undiscovered whisper must error");
    let msg = err.to_string();
    assert!(msg.contains("whisper-cli"), "names the missing binary: {msg}");
    assert!(msg.contains("ggml"), "names the missing model: {msg}");
}

#[cfg(unix)]
#[tokio::test]
async fn webm_input_is_converted_with_ffmpeg_for_whisper() {
    let _t = TestRoot::new();
    let home = TestHome::new();
    let script = write_executable(&home.path.join("fakebin").join("whisper-cli"), FAKE_WHISPER_OK);
    let _bin = EnvVar::set("DIAS_WHISPER_BIN", &script.to_string_lossy());
    place_whisper_model(&home, "ggml-tiny.bin");
    let ffmpeg = write_executable(&home.path.join("fakebin").join("ffmpeg"), FAKE_FFMPEG);
    let _ff = EnvVar::set("DIAS_FFMPEG_BIN", &ffmpeg.to_string_lossy());
    let seen = home.path.join("seen-input.txt");
    let _seen = EnvVar::set("FAKE_WHISPER_SEEN", &seen.to_string_lossy());
    let audio = home.path.join("memo.webm");
    std::fs::write(&audio, b"FAKE-WEBM-BYTES").unwrap();

    let out = SpeechTranscribe
        .execute(json!({ "path": audio.to_string_lossy(), "engine": "whisper" }))
        .await
        .expect("webm should convert then transcribe");
    assert_eq!(out["engine"], "whisper");
    let seen_text = std::fs::read_to_string(&seen).unwrap();
    let seen_path = seen_text.trim();
    assert!(
        seen_path.ends_with(".wav"),
        "whisper must receive the converted WAV, got: {seen_path}"
    );
}

#[tokio::test]
async fn provider_transcribe_verbose_json_returns_detected_language() {
    let _t = TestRoot::new();
    let home = TestHome::new();
    let mock = start_mock_audio_with(|raw| {
        if raw.contains("/audio/transcriptions") {
            Scripted::new(
                200,
                "application/json",
                serde_json::to_vec(&json!({ "text": FAKE_TRANSCRIPT, "language": "vi" }))
                    .unwrap(),
            )
        } else {
            happy_responder(raw)
        }
    })
    .await;
    home.write_providers(&providers_doc("custom", "test-key", &mock.base_url));
    let audio = home.path.join("voice.mp3");
    std::fs::write(&audio, b"FAKE-AUDIO").unwrap();

    let out = SpeechTranscribe
        .execute(json!({ "path": audio.to_string_lossy(), "engine": "provider" }))
        .await
        .expect("provider transcribe should succeed");
    assert_eq!(out["engine"], "provider");
    assert_eq!(out["language"], "vi");
    let reqs = recorded(&mock);
    assert_eq!(reqs.len(), 1);
    assert!(reqs[0].contains("verbose_json"), "verbose_json was requested");
}

#[tokio::test]
async fn provider_transcribe_retries_plain_json_after_verbose_400() {
    let _t = TestRoot::new();
    let home = TestHome::new();
    let mock = start_mock_audio_with(|raw| {
        if raw.contains("/audio/transcriptions") && raw.contains("verbose_json") {
            Scripted::new(
                400,
                "application/json",
                openai_error_body("response_format verbose_json is not supported"),
            )
        } else {
            happy_responder(raw)
        }
    })
    .await;
    home.write_providers(&providers_doc("custom", "test-key", &mock.base_url));
    let audio = home.path.join("voice.mp3");
    std::fs::write(&audio, b"FAKE-AUDIO").unwrap();

    let out = SpeechTranscribe
        .execute(json!({ "path": audio.to_string_lossy(), "engine": "provider" }))
        .await
        .expect("the plain-json retry should succeed");
    assert_eq!(out["text"], FAKE_TRANSCRIPT);
    assert_eq!(out["engine"], "provider");
    let reqs = recorded(&mock);
    assert_eq!(reqs.len(), 2, "verbose attempt + one plain retry");
    assert!(reqs[0].contains("verbose_json"));
    assert!(!reqs[1].contains("verbose_json"), "retry drops verbose_json");
    assert!(reqs[1].contains("response_format"), "retry still names a format");
}

#[tokio::test]
async fn transcribe_unknown_engine_is_invalid_args() {
    let _t = TestRoot::new();
    let home = TestHome::new();
    let audio = home.path.join("voice.mp3");
    std::fs::write(&audio, b"FAKE-AUDIO").unwrap();
    let err = SpeechTranscribe
        .execute(json!({ "path": audio.to_string_lossy(), "engine": "bogus" }))
        .await
        .expect_err("a bogus engine must error");
    assert!(matches!(err, ToolError::InvalidArgs(_)), "{err}");
    assert!(err.to_string().contains("unknown engine"), "{err}");
}

#[cfg(unix)]
#[tokio::test]
async fn transcribe_availability_prefers_whisper_then_provider() {
    let _t = TestRoot::new();
    let home = TestHome::new();

    // Neither tier: unavailable with the combined reason.
    let _bin = EnvVar::set("DIAS_WHISPER_BIN", "/nonexistent/whisper-cli");
    let _model = EnvVar::set("DIAS_WHISPER_MODEL", "/nonexistent/ggml-tiny.bin");
    let (available, engine, reason) = transcribe_availability();
    assert!(!available);
    assert!(engine.is_none());
    let reason = reason.expect("a reason is given");
    assert!(reason.contains("providers.json"), "reason: {reason}");
    assert!(reason.contains("whisper-cli"), "reason: {reason}");

    // Provider only: engine = provider.
    home.write_providers(&providers_doc("custom", "k", "http://127.0.0.1:1/v1"));
    let (available, engine, reason) = transcribe_availability();
    assert!(available);
    assert_eq!(engine.as_deref(), Some("provider"));
    assert!(reason.is_none());
    drop(_bin);
    drop(_model);

    // Whisper discovered: it wins over the provider.
    let script = write_executable(&home.path.join("fakebin").join("whisper-cli"), FAKE_WHISPER_OK);
    let _bin2 = EnvVar::set("DIAS_WHISPER_BIN", &script.to_string_lossy());
    place_whisper_model(&home, "ggml-tiny.bin");
    let (available, engine, reason) = transcribe_availability();
    assert!(available);
    assert_eq!(engine.as_deref(), Some("whisper"));
    assert!(reason.is_none());
}
