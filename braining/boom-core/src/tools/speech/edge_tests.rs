//! Tests for the Edge TTS engine: token derivation against an
//! independently computed vector, text cleaning / escaping /
//! chunking, SSML construction, frame parsing, voice resolution —
//! and end-to-end synthesis against a mock WebSocket server that
//! speaks the read-aloud protocol back (including the 403
//! clock-skew retry). The live smoke at the bottom is `#[ignore]`d
//! and runs only when explicitly requested.

use std::sync::{Arc, Mutex};

use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::*;
use crate::tools::test_support::TestRoot;

/// RAII env override, restored on drop. Used under the TestRoot
/// lock like every other env-mutating suite in this crate.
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

// ---------------------------------------------------------------------------
// Token derivation
// ---------------------------------------------------------------------------

#[test]
fn sec_ms_gec_matches_independent_vector() {
    // Computed independently (Python hashlib, straight from the
    // unix timestamp) for unix 1794000000: ticks =
    // (1794000000 + 11644473600) floored to 300 s, ×10^7 =
    // 134384736000000000, hashed with the token.
    assert_eq!(
        sec_ms_gec(1_794_000_000),
        "5740FFB90C9348D051F8AB34FEED5EE03907C63D234E237C7CBFB17A4F969E39"
    );
    // Any timestamp inside the same 5-minute window yields the
    // same token.
    assert_eq!(sec_ms_gec(1_794_000_000), sec_ms_gec(1_794_000_299));
    // The next window differs.
    assert_ne!(sec_ms_gec(1_794_000_000), sec_ms_gec(1_794_000_300));
}

// ---------------------------------------------------------------------------
// Text preparation
// ---------------------------------------------------------------------------

#[test]
fn clean_text_replaces_service_rejected_controls() {
    assert_eq!(clean_text("a\u{b}b\u{1}c\td"), "a b c\td");
    assert_eq!(clean_text("plain"), "plain");
}

#[test]
fn escape_xml_escapes_ampersand_first() {
    assert_eq!(escape_xml("a & b <c> &lt;"), "a &amp; b &lt;c&gt; &amp;lt;");
}

#[test]
fn chunk_text_keeps_short_text_whole() {
    assert_eq!(chunk_text("Xin chào. Hôm nay trời đẹp."), vec![
        "Xin chào. Hôm nay trời đẹp."
    ]);
    assert!(chunk_text("   ").is_empty());
}

#[test]
fn chunk_text_splits_long_text_within_budget() {
    // ~240 sentences of Vietnamese, well past one chunk.
    let sentence = "Đây là một câu tiếng Việt khá dài để kiểm tra việc chia đoạn. ";
    let text = sentence.repeat(240);
    let chunks = chunk_text(&text);
    assert!(chunks.len() > 1, "long text must split: {}", chunks.len());
    for c in &chunks {
        assert!(
            escaped_len(c) <= MAX_CHUNK_ESCAPED_BYTES,
            "chunk over budget: {} bytes",
            escaped_len(c)
        );
        assert!(!c.trim().is_empty());
    }
    // No content lost (modulo trims at boundaries).
    let rejoined: usize = chunks.iter().map(|c| c.chars().count()).sum();
    let original = text.trim().chars().count();
    assert!(rejoined >= original - chunks.len(), "content preserved");
}

#[test]
fn chunk_text_handles_unbroken_and_entity_heavy_text() {
    let word = "x".repeat(10_000);
    let chunks = chunk_text(&word);
    assert!(chunks.len() >= 3);
    for c in &chunks {
        assert!(escaped_len(c) <= MAX_CHUNK_ESCAPED_BYTES);
    }
    // Escape-heavy: every char becomes 5 bytes escaped.
    let amps = "&".repeat(3_000);
    let chunks = chunk_text(&amps);
    assert!(chunks.len() >= 4, "& chunks: {}", chunks.len());
    for c in &chunks {
        assert!(escaped_len(c) <= MAX_CHUNK_ESCAPED_BYTES);
    }
}

// ---------------------------------------------------------------------------
// SSML + frames
// ---------------------------------------------------------------------------

#[test]
fn build_ssml_carries_voice_prosody_and_escaped_text() {
    let ssml = build_ssml(
        "vi-VN-HoaiMyNeural",
        "vi-VN",
        "+10%",
        "+0Hz",
        &escape_xml("Cá & cơm <ngon>"),
    );
    assert!(ssml.contains("xml:lang='vi-VN'"));
    assert!(ssml.contains("<voice name='vi-VN-HoaiMyNeural'>"));
    assert!(ssml.contains("<prosody pitch='+0Hz' rate='+10%' volume='+0%'>"));
    assert!(ssml.contains("Cá &amp; cơm &lt;ngon&gt;"));
}

#[test]
fn config_frame_names_the_output_format() {
    let frame = speech_config_frame();
    assert!(frame.contains("Path:speech.config"));
    assert!(frame.contains("\"outputFormat\":\"audio-24khz-48kbitrate-mono-mp3\""));
}

#[test]
fn parse_audio_frame_extracts_payload() {
    // Real frame layout (per the working Go/Python clients):
    // [2-byte BE header length][header block, trailing \r\n
    // counted in the length][payload immediately after].
    let mut frame = Vec::new();
    let header = "Path:audio\r\nContent-Type:audio/mpeg\r\n";
    frame.extend_from_slice(&(header.len() as u16).to_be_bytes());
    frame.extend_from_slice(header.as_bytes());
    frame.extend_from_slice(b"MP3DATA");
    assert_eq!(parse_audio_frame(&frame).unwrap(), Some(b"MP3DATA".to_vec()));

    // Terminal frame: no Content-Type, no payload.
    let mut term = Vec::new();
    let h2 = "Path:audio\r\n";
    term.extend_from_slice(&(h2.len() as u16).to_be_bytes());
    term.extend_from_slice(h2.as_bytes());
    assert_eq!(parse_audio_frame(&term).unwrap(), None);

    // Wrong path / wrong content type / truncated are errors.
    let mut bad = Vec::new();
    let h3 = "Path:response\r\nContent-Type:audio/mpeg";
    bad.extend_from_slice(&(h3.len() as u16).to_be_bytes());
    bad.extend_from_slice(h3.as_bytes());
    bad.extend_from_slice(b"xx");
    assert!(parse_audio_frame(&bad).is_err());
    assert!(parse_audio_frame(&[0, 200, 1, 2]).is_err());
    assert!(parse_audio_frame(&[0]).is_err());
}

#[test]
fn mp3_validation_rejects_error_pages() {
    let mut good = b"ID3".to_vec();
    good.extend(std::iter::repeat(0u8).take(300));
    assert!(looks_like_mp3(&good));
    let mut sync = vec![0xFF, 0xFB];
    sync.extend(std::iter::repeat(0u8).take(300));
    assert!(looks_like_mp3(&sync));
    let html = "<html><body>403 Forbidden</body></html>".repeat(10);
    assert!(!looks_like_mp3(html.as_bytes()));
    assert!(!looks_like_mp3(b"ID3"), "too short is not audio");
}

// ---------------------------------------------------------------------------
// Voices
// ---------------------------------------------------------------------------

#[test]
fn parse_voices_reads_the_service_shape() {
    let json = r#"[
      {"Name":"Microsoft Server Speech Text to Speech Voice (vi-VN, HoaiMyNeural)",
       "ShortName":"vi-VN-HoaiMyNeural","Gender":"Female","Locale":"vi-VN",
       "FriendlyName":"Microsoft HoaiMy Online (Natural) - Vietnamese (Vietnam)"},
      {"Name":"x","ShortName":"en-US-AriaNeural","Gender":"Female","Locale":"en-US",
       "FriendlyName":"Microsoft Aria Online (Natural) - English (United States)"}
    ]"#;
    let voices = parse_voices(json).unwrap();
    assert_eq!(voices.len(), 2);
    assert_eq!(voices[0].name, "vi-VN-HoaiMyNeural");
    assert_eq!(voices[0].locale, "vi-VN");
    assert_eq!(voices[0].gender, "Female");
}

#[test]
fn vietnamese_detection_uses_diacritics() {
    assert!(detect_vietnamese("Xin chào, hôm nay trời đẹp quá"));
    assert!(detect_vietnamese("Đường về nhà"));
    assert!(!detect_vietnamese("Hello, the weather is nice today"));
    assert!(!detect_vietnamese("Bonjour le monde"));
}

fn sample_voices() -> Vec<EdgeVoice> {
    vec![
        EdgeVoice { name: "vi-VN-HoaiMyNeural".into(), locale: "vi-VN".into(), gender: "Female".into(), friendly_name: String::new() },
        EdgeVoice { name: "vi-VN-NamMinhNeural".into(), locale: "vi-VN".into(), gender: "Male".into(), friendly_name: String::new() },
        EdgeVoice { name: "en-US-AriaNeural".into(), locale: "en-US".into(), gender: "Female".into(), friendly_name: String::new() },
        EdgeVoice { name: "en-US-GuyNeural".into(), locale: "en-US".into(), gender: "Male".into(), friendly_name: String::new() },
        EdgeVoice { name: "en-GB-SoniaNeural".into(), locale: "en-GB".into(), gender: "Female".into(), friendly_name: String::new() },
    ]
}

#[test]
fn resolve_voice_defaults_by_language_and_text() {
    let voices = sample_voices();
    // Vietnamese text → HoaiMy by default.
    let (v, l) = resolve_voice(&voices, None, None, "Xin chào các bạn");
    assert_eq!(v, "vi-VN-HoaiMyNeural");
    assert_eq!(l, "vi-VN");
    // Explicit language wins over text.
    let (v, _) = resolve_voice(&voices, None, Some("en"), "Xin chào");
    assert_eq!(v, "en-US-AriaNeural");
    // Plain English → en-US preference.
    let (v, _) = resolve_voice(&voices, None, None, "Hello there");
    assert_eq!(v, "en-US-AriaNeural");
    // Language with region.
    let (v, l) = resolve_voice(&voices, None, Some("en-GB"), "Hello");
    assert_eq!(v, "en-GB-SoniaNeural");
    assert_eq!(l, "en-GB");
}

#[test]
fn resolve_voice_honours_explicit_voice() {
    let voices = sample_voices();
    let (v, _) = resolve_voice(&voices, Some("vi-VN-NamMinhNeural"), None, "Hello");
    assert_eq!(v, "vi-VN-NamMinhNeural");
    // Friendly substring match.
    let (v, _) = resolve_voice(&voices, Some("NamMinh"), None, "Hello");
    assert_eq!(v, "vi-VN-NamMinhNeural");
    // Unknown full name is trusted as-is.
    let (v, l) = resolve_voice(&voices, Some("fr-FR-DeniseNeural"), None, "Bonjour");
    assert_eq!(v, "fr-FR-DeniseNeural");
    assert_eq!(l, "fr-FR");
}

// ---------------------------------------------------------------------------
// Mock WebSocket server: speaks the protocol back
// ---------------------------------------------------------------------------

/// A fake but plausible mp3 payload (ID3 header + padding).
fn fake_mp3() -> Vec<u8> {
    let mut v = b"ID3".to_vec();
    v.extend(std::iter::repeat(0x55u8).take(400));
    v
}

fn audio_frame(payload: &[u8]) -> Vec<u8> {
    let header = "Path:audio\r\nContent-Type:audio/mpeg\r\n";
    let mut frame = Vec::new();
    frame.extend_from_slice(&(header.len() as u16).to_be_bytes());
    frame.extend_from_slice(header.as_bytes());
    frame.extend_from_slice(payload);
    frame
}

#[derive(Default)]
struct MockSeen {
    configs: Vec<String>,
    ssmls: Vec<String>,
}

/// Accept one WS connection and run a scripted exchange:
/// record the two client frames, then reply turn.start, one
/// audio frame (if `with_audio`), and turn.end.
async fn serve_one_mock(stream: tokio::net::TcpStream, seen: Arc<Mutex<MockSeen>>, with_audio: bool) {
    let mut ws = tokio_tungstenite::accept_async(stream).await.expect("mock accept");
    for slot in 0..2 {
        let msg = ws.next().await.expect("client frame").expect("client frame ok");
        let text = msg.to_text().expect("text frame").to_string();
        let mut seen = seen.lock().unwrap();
        if slot == 0 {
            seen.configs.push(text);
        } else {
            seen.ssmls.push(text);
        }
    }
    ws.send(Message::Text(
        "X-RequestId:x\r\nPath:turn.start\r\n\r\n{}".into(),
    ))
    .await
    .unwrap();
    if with_audio {
        ws.send(Message::Binary(audio_frame(&fake_mp3()).into()))
            .await
            .unwrap();
    }
    ws.send(Message::Text("X-RequestId:x\r\nPath:turn.end\r\n\r\n{}".into()))
        .await
        .unwrap();
    let _ = ws.close(None).await;
}

#[tokio::test]
async fn speak_edge_against_mock_ws() {
    let _t = TestRoot::new();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(MockSeen::default()));
    let seen2 = seen.clone();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        serve_one_mock(stream, seen2, true).await;
    });
    let _env = EnvVar::set("BOOM_EDGE_TTS_WS_URL", &format!("ws://{addr}/edge/v1"));

    let out = speak_edge("Xin chào, đây là Boom.", None, None, "+0%", "+0Hz")
        .await
        .expect("mock synthesis should succeed");
    assert_eq!(out.bytes, fake_mp3());
    assert_eq!(out.voice, "vi-VN-HoaiMyNeural", "Vietnamese default voice");
    server.await.unwrap();

    let seen = seen.lock().unwrap();
    assert_eq!(seen.configs.len(), 1);
    assert!(seen.configs[0].contains("Path:speech.config"));
    assert_eq!(seen.ssmls.len(), 1);
    assert!(seen.ssmls[0].contains("Path:ssml"));
    assert!(seen.ssmls[0].contains("<voice name='vi-VN-HoaiMyNeural'>"), "ssml: {}", seen.ssmls[0]);
    assert!(seen.ssmls[0].contains("Xin chào, đây là Boom."));
}

#[tokio::test]
async fn speak_edge_no_audio_is_an_error_not_a_file() {
    let _t = TestRoot::new();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(MockSeen::default()));
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        serve_one_mock(stream, seen, false).await;
    });
    let _env = EnvVar::set("BOOM_EDGE_TTS_WS_URL", &format!("ws://{addr}/edge/v1"));

    let err = speak_edge("Hello there.", None, None, "+0%", "+0Hz")
        .await
        .expect_err("no audio must be an error");
    assert!(err.to_string().contains("no audio"), "{err}");
    server.await.unwrap();
}

#[tokio::test]
async fn speak_edge_retries_once_on_403_with_server_date() {
    let _t = TestRoot::new();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(MockSeen::default()));
    let seen2 = seen.clone();
    let server = tokio::spawn(async move {
        // First connection: a raw 403 whose Date is an hour ahead
        // of the client clock — the client must apply the skew and
        // retry, and the second connection is served normally.
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut buf = vec![0u8; 4096];
        let _ = stream.read(&mut buf).await.unwrap();
        let date = chrono::Utc::now() + chrono::Duration::hours(1);
        let resp = format!(
            "HTTP/1.1 403 Forbidden\r\nDate: {}\r\nContent-Length: 0\r\n\r\n",
            date.format("%a, %d %b %Y %H:%M:%S GMT")
        );
        stream.write_all(resp.as_bytes()).await.unwrap();
        drop(stream);
        let (stream, _) = listener.accept().await.unwrap();
        serve_one_mock(stream, seen2, true).await;
    });
    let _env = EnvVar::set("BOOM_EDGE_TTS_WS_URL", &format!("ws://{addr}/edge/v1"));

    let out = speak_edge("Hello from the skew test.", None, None, "+0%", "+0Hz")
        .await
        .expect("skew retry should recover");
    assert_eq!(out.bytes, fake_mp3());
    server.await.unwrap();
    // The skew is process-global state: reset it so no later test
    // in this process inherits a +1h token window.
    CLOCK_SKEW_SECS.store(0, Ordering::Relaxed);
}

// ---------------------------------------------------------------------------
// Live smoke — only with --ignored; needs real egress to the
// service. Generates one Vietnamese and one English sample into
// $BOOM_TTS_SMOKE_DIR.
// ---------------------------------------------------------------------------

#[tokio::test]
#[ignore = "live Edge TTS smoke; run explicitly with --ignored"]
async fn live_edge_synthesis_smoke() {
    let dir = std::env::var("BOOM_TTS_SMOKE_DIR")
        .expect("set BOOM_TTS_SMOKE_DIR to the evidence samples dir");
    std::fs::create_dir_all(&dir).unwrap();

    let (voices, live) = edge_voices().await;
    assert!(live, "voice list should be the live service list");
    assert!(
        voices.iter().any(|v| v.name == "vi-VN-HoaiMyNeural"),
        "vi-VN-HoaiMyNeural must exist in the live list"
    );

    let vi = speak_edge(
        "Xin chào, tôi là Boom. Tôi có thể đọc văn bản thành giọng nói.",
        None,
        None,
        "+0%",
        "+0Hz",
    )
    .await
    .expect("live Vietnamese synthesis");
    assert_eq!(vi.voice, "vi-VN-HoaiMyNeural");
    assert!(looks_like_mp3(&vi.bytes));
    let vi_path = format!("{dir}/edge-vi.mp3");
    std::fs::write(&vi_path, &vi.bytes).unwrap();
    eprintln!(
        "VI sample: {} bytes, ~{:.1}s -> {vi_path}",
        vi.bytes.len(),
        mp3_duration_secs(vi.bytes.len())
    );

    let en = speak_edge(
        "Hello, I am Boom. I can turn text into speech.",
        None,
        None,
        "+0%",
        "+0Hz",
    )
    .await
    .expect("live English synthesis");
    assert!(looks_like_mp3(&en.bytes));
    let en_path = format!("{dir}/edge-en.mp3");
    std::fs::write(&en_path, &en.bytes).unwrap();
    eprintln!(
        "EN sample ({}): {} bytes, ~{:.1}s -> {en_path}",
        en.voice,
        en.bytes.len(),
        mp3_duration_secs(en.bytes.len())
    );
}
