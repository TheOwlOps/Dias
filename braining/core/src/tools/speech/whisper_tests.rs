//! Pure tests for the whisper.cpp output parsing and model
//! ranking. Discovery + process-level behavior is covered by the
//! tool-level tests in `speech_tests.rs` (which own the env lock).

use super::*;

#[test]
fn parses_whisper_cpp_json_shape() {
    // The real whisper.cpp `-oj` shape: a `transcription` array of
    // segment objects + `result.language`.
    let raw = r#"{
        "result": { "language": "en" },
        "transcription": [
            { "text": " And so my fellow Americans" },
            { "text": " ask what you can do." }
        ]
    }"#;
    let out = parse_whisper_json(raw, None).expect("parses");
    assert_eq!(out.text, "And so my fellow Americans ask what you can do.");
    assert_eq!(out.language.as_deref(), Some("en"));
}

#[test]
fn parses_segments_shape_and_top_level_language() {
    let raw = r#"{
        "language": "vi",
        "segments": [ { "text": "Xin chào" }, { "text": " các bạn" } ]
    }"#;
    let out = parse_whisper_json(raw, None).expect("parses");
    assert_eq!(out.text, "Xin chào các bạn");
    assert_eq!(out.language.as_deref(), Some("vi"));
}

#[test]
fn language_falls_back_to_the_hint() {
    let raw = r#"{ "transcription": [ { "text": " bonjour" } ] }"#;
    let out = parse_whisper_json(raw, Some("fr")).expect("parses");
    assert_eq!(out.language.as_deref(), Some("fr"));
    let out = parse_whisper_json(raw, None).expect("parses");
    assert_eq!(out.language, None);
}

#[test]
fn empty_or_garbage_json_is_none() {
    assert!(parse_whisper_json("not json{", None).is_none());
    assert!(parse_whisper_json(r#"{ "transcription": [] }"#, None).is_none());
    assert!(parse_whisper_json(r#"{ "transcription": [ { "text": "   " } ] }"#, None).is_none());
}

#[test]
fn lang_hint_normalizes_for_whisper_cli() {
    assert_eq!(whisper_lang(None), "auto");
    assert_eq!(whisper_lang(Some("vi-VN")), "vi");
    assert_eq!(whisper_lang(Some("en")), "en");
    assert_eq!(whisper_lang(Some("  ")), "auto");
}

#[test]
fn ffmpeg_fallback_prefers_dias_bin_then_newest_registry_build() {
    let home = tempfile::tempdir().unwrap();
    let registry = tempfile::tempdir().unwrap();
    // Nothing anywhere → no fallback.
    assert_eq!(
        ffmpeg_fallback_in(home.path(), Some(registry.path()), "linux"),
        None
    );
    assert_eq!(ffmpeg_fallback_in(home.path(), None, "linux"), None);
    // Registry only: two builds → the newest directory name wins.
    for build in ["ffmpeg-1011", "ffmpeg-1013"] {
        let d = registry.path().join(build);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("ffmpeg-linux"), b"fake").unwrap();
    }
    assert_eq!(
        ffmpeg_fallback_in(home.path(), Some(registry.path()), "linux"),
        Some(registry.path().join("ffmpeg-1013").join("ffmpeg-linux"))
    );
    // Dias's own bin dir beats the registry.
    let bin = home.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(bin.join("ffmpeg"), b"fake").unwrap();
    assert_eq!(
        ffmpeg_fallback_in(home.path(), Some(registry.path()), "linux"),
        Some(bin.join("ffmpeg"))
    );
    // Windows names are different files: nothing matches there.
    assert_eq!(
        ffmpeg_fallback_in(home.path(), Some(registry.path()), "windows"),
        None
    );
}

#[test]
fn model_rank_orders_the_tiers() {
    assert!(model_rank("ggml-large-v3-turbo.bin") < model_rank("ggml-large-v3.bin"));
    assert!(model_rank("ggml-large-v3.bin") < model_rank("ggml-medium.bin"));
    assert!(model_rank("ggml-medium.bin") < model_rank("ggml-small.bin"));
    assert!(model_rank("ggml-small.bin") < model_rank("ggml-base.bin"));
    assert!(model_rank("ggml-base.bin") < model_rank("ggml-tiny.bin"));
    assert!(model_rank("ggml-tiny.bin") < model_rank("ggml-custom-thing.bin"));
    // The `.en` variants rank with their tier.
    assert_eq!(model_rank("ggml-tiny.en.bin"), model_rank("ggml-tiny.bin"));
    // Within one tier the measured variant order wins: q5 beats
    // q8 beats the unquantised build beats any other variant
    // (bench2: the turbo builds tied on word-error rate, so the
    // sub-rank is by cost — see the module docs in whisper.rs).
    assert!(model_sub_rank("ggml-large-v3-turbo-q5_0.bin") < model_sub_rank("ggml-large-v3-turbo-q8_0.bin"));
    assert!(model_sub_rank("ggml-large-v3-turbo-q8_0.bin") < model_sub_rank("ggml-large-v3-turbo.bin"));
    assert!(model_sub_rank("ggml-large-v3-turbo.bin") < model_sub_rank("ggml-large-v3-turbo-q4_0.bin"));
    // All three turbo variants present at once: sorting by the
    // same (tier, sub-rank, name) key `discover_model_in` uses
    // picks q5_0 first, then q8_0, then the full build.
    let mut names = vec![
        "ggml-large-v3-turbo.bin",
        "ggml-large-v3-turbo-q8_0.bin",
        "ggml-large-v3-turbo-q5_0.bin",
    ];
    names.sort_by(|a, b| {
        model_rank(a)
            .cmp(&model_rank(b))
            .then_with(|| model_sub_rank(a).cmp(&model_sub_rank(b)))
            .then_with(|| a.cmp(b))
    });
    assert_eq!(
        names,
        vec![
            "ggml-large-v3-turbo-q5_0.bin",
            "ggml-large-v3-turbo-q8_0.bin",
            "ggml-large-v3-turbo.bin",
        ]
    );
    // Sub-rank never crosses tiers: even the best base variant
    // still loses to the worst turbo variant.
    assert!(model_rank("ggml-base-q5_0.bin") > model_rank("ggml-large-v3-turbo-q4_0.bin"));
}
