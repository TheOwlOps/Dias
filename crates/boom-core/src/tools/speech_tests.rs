//! Tests for the speech tools: a raw-TCP mock of an OpenAI-compatible
//! audio endpoint + providers.json fixtures in a temp `$BOOM_HOME`.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::super::test_support::TestRoot;
use super::*;

const FAKE_MP3: &[u8] = b"FAKE-MP3-AUDIO-BYTES";
const FAKE_TRANSCRIPT: &str = "xin chao, day la ban ghi am";

/// RAII guard pointing `$BOOM_HOME` at a fresh temp dir (restored on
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
        let prev = std::env::var("BOOM_HOME").ok();
        std::env::set_var("BOOM_HOME", dir.path());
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
            Some(v) => std::env::set_var("BOOM_HOME", v),
            None => std::env::remove_var("BOOM_HOME"),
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

/// Minimal HTTP/1.1 mock: records each raw request, answers
/// /audio/speech with fake MP3 bytes and /audio/transcriptions with
/// a JSON transcript — mirroring the raw-TcpListener mock in mcp.rs.
async fn start_mock_audio() -> MockAudio {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock audio server");
    let addr = listener.local_addr().expect("local addr");
    let requests = Arc::new(Mutex::new(Vec::new()));
    let reqs2 = requests.clone();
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
            reqs2
                .lock()
                .unwrap()
                .push(String::from_utf8_lossy(&raw).into_owned());
            let (status, ctype, body): (u16, &str, Vec<u8>) = if head.contains("/audio/speech") {
                (200, "audio/mpeg", FAKE_MP3.to_vec())
            } else if head.contains("/audio/transcriptions") {
                (
                    200,
                    "application/json",
                    serde_json::to_vec(&json!({ "text": FAKE_TRANSCRIPT })).unwrap(),
                )
            } else {
                (404, "text/plain", b"not found".to_vec())
            };
            let resp = format!(
                "HTTP/1.1 {status} OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = sock.write_all(resp.as_bytes()).await;
            let _ = sock.write_all(&body).await;
        }
    });
    MockAudio {
        base_url: format!("http://{addr}/v1"),
        requests,
        _handle: handle,
    }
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
        .execute(json!({ "text": "Hello Boom" }))
        .await
        .expect("speak should succeed");
    assert_eq!(out["model"], "tts-1");
    assert_eq!(out["bytes"], FAKE_MP3.len());
    let path = out["path"].as_str().expect("path in result");
    assert!(path.starts_with(home.path.to_string_lossy().as_ref()), "default output lives under BOOM_HOME: {path}");
    assert_eq!(std::fs::read(path).unwrap(), FAKE_MP3);

    let reqs = recorded(&mock);
    assert_eq!(reqs.len(), 1);
    let raw = &reqs[0];
    assert!(raw.starts_with("POST /v1/audio/speech"), "request line: {}", raw.lines().next().unwrap_or(""));
    let lower = raw.to_lowercase();
    assert!(lower.contains("authorization: bearer test-key-123"), "auth header sent");
    assert!(raw.contains("\"input\":\"Hello Boom\""), "JSON body carries the text");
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
        .execute(json!({ "text": "hi", "output_path": target.to_string_lossy() }))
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
            .execute(json!({ "text": "hi" }))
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
        .execute(json!({ "text": "hi" }))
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
        .execute(json!({ "text": "hi" }))
        .await
        .expect_err("no providers.json must error");
    assert!(err.to_string().contains("providers.json"), "{err}");
}
