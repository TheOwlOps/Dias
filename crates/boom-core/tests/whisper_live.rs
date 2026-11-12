//! Live whisper.cpp acceptance test against a REAL whisper.cpp
//! build and ggml model on this machine.
//!
//! Gated: without `BOOM_WHISPER_LIVE_WAV` set, the test prints a
//! skip notice and passes, so the normal suite stays green on
//! machines without a whisper.cpp install. Run with:
//!
//!   BOOM_WHISPER_BIN=/path/to/whisper-cli \
//!   BOOM_WHISPER_MODEL=/path/to/ggml-tiny.en.bin \
//!   BOOM_WHISPER_LIVE_WAV=/path/to/jfk.wav \
//!     cargo test -p boom-core --test whisper_live -- --nocapture --test-threads=1
//!
//! `BOOM_WHISPER_LIVE_WAV` must point at the whisper.cpp `jfk.wav`
//! sample clip (the short JFK "ask not what your country can do
//! for you" recording shipped with whisper.cpp); the assertions
//! pin that transcript. Note the tiny.en model is English-only:
//! this proves the end-to-end chain (discovery → WAV → whisper-cli
//! → JSON parse → tool result), not Vietnamese accuracy.

use boom_core::tools::speech::SpeechTranscribe;
use boom_core::tools::Tool;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn speech_transcribe_live_whisper_jfk() {
    let Ok(wav) = std::env::var("BOOM_WHISPER_LIVE_WAV") else {
        eprintln!("BOOM_WHISPER_LIVE_WAV not set — skipping live whisper acceptance");
        return;
    };
    // Fresh BOOM_HOME: no providers.json, so only the local
    // whisper tier can possibly carry this transcription.
    let home = tempfile::tempdir().expect("temp home");
    std::env::set_var("BOOM_HOME", home.path());

    let out = SpeechTranscribe
        .execute(serde_json::json!({
            "path": wav,
            "engine": "whisper",
        }))
        .await
        .expect("live whisper transcription should succeed");
    eprintln!("live whisper result: {out}");
    assert_eq!(out["engine"], "whisper");
    assert_eq!(out["provider"], "whisper.cpp (local)");
    assert_eq!(out["language"], "en");
    let text = out["text"]
        .as_str()
        .expect("transcript text")
        .to_lowercase();
    assert!(
        text.contains("ask not what your country can do for you"),
        "JFK transcript mismatch: {text}"
    );
    assert!(
        text.contains("ask what you can do for your country"),
        "JFK transcript mismatch: {text}"
    );
    let model = out["model"].as_str().expect("model name");
    assert!(
        model.starts_with("ggml-") && model.ends_with(".bin"),
        "model: {model}"
    );
}
