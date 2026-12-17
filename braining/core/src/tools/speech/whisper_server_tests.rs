//! Pure tests for the warm whisper-server path: response
//! parsing, language-name normalization, sibling discovery and
//! the supervisor's respawn truth table. Process behaviour
//! (spawn/reuse/fallback against a real server binary) is
//! covered by the gated live test in `tests/whisper_live.rs`.

use std::time::Duration;

use super::*;

#[test]
fn parses_server_verbose_json_and_normalizes_the_language_name() {
    // The real whisper-server verbose_json shape: full language
    // NAME, text with a leading space and trailing newline.
    let raw = r#"{
        "task": "transcribe",
        "language": "vietnamese",
        "duration": 6.25,
        "text": " Xin chào Việt Nam.\n",
        "segments": [ { "id": 0, "text": " Xin chào Việt Nam." } ]
    }"#;
    let out = parse_server_json(raw, None).expect("parses");
    assert_eq!(out.text, "Xin chào Việt Nam.");
    assert_eq!(out.language.as_deref(), Some("vi"));
}

#[test]
fn server_text_falls_back_to_segments() {
    let raw = r#"{
        "language": "english",
        "text": "  ",
        "segments": [ { "text": " And so," }, { "text": " my fellow Americans" } ]
    }"#;
    let out = parse_server_json(raw, None).expect("parses");
    assert_eq!(out.text, "And so, my fellow Americans");
    assert_eq!(out.language.as_deref(), Some("en"));
}

#[test]
fn server_text_collapses_segment_newlines() {
    // The server's `text` joins segment lines with "\n" — the
    // transcript must come out as one run of prose, matching
    // the cold path's shape.
    let raw = r#"{ "language": "english", "text": " ask not what your country can\n do for you" }"#;
    let out = parse_server_json(raw, None).expect("parses");
    assert_eq!(out.text, "ask not what your country can do for you");
}

#[test]
fn server_language_falls_back_to_hint_then_raw() {    // Unknown language name + a hint → the hint.
    let raw = r#"{ "language": "klingon", "text": " tlhIngan" }"#;
    let out = parse_server_json(raw, Some("tlh")).expect("parses");
    assert_eq!(out.language.as_deref(), Some("tlh"));
    // A short code-shaped value passes through as a code.
    let raw = r#"{ "language": "vi", "text": " chào" }"#;
    let out = parse_server_json(raw, None).expect("parses");
    assert_eq!(out.language.as_deref(), Some("vi"));
    // No language at all → the hint, else None.
    let raw = r#"{ "text": " bonjour" }"#;
    let out = parse_server_json(raw, Some("fr")).expect("parses");
    assert_eq!(out.language.as_deref(), Some("fr"));
    let out = parse_server_json(raw, None).expect("parses");
    assert_eq!(out.language, None);
}

#[test]
fn server_empty_or_garbage_json_is_none() {
    assert!(parse_server_json("not json{", None).is_none());
    assert!(parse_server_json(r#"{ "text": "   " }"#, None).is_none());
    assert!(parse_server_json(r#"{ "text": "", "segments": [] }"#, None).is_none());
}

#[test]
fn language_names_map_to_iso_codes() {
    assert_eq!(lang_code_from_name("vietnamese"), Some("vi"));
    assert_eq!(lang_code_from_name("english"), Some("en"));
    assert_eq!(lang_code_from_name("haitian creole"), Some("ht"));
    assert_eq!(lang_code_from_name("cantonese"), Some("yue"));
    assert_eq!(lang_code_from_name("klingon"), None);
    // The table must stay sorted for the binary search.
    let names: Vec<&str> = LANG_NAME_TO_CODE.iter().map(|(n, _)| *n).collect();
    let mut sorted = names.clone();
    sorted.sort_unstable();
    assert_eq!(names, sorted, "language table out of order");
}

#[test]
fn sibling_server_binary_sits_next_to_the_cli() {
    let dir = tempfile::tempdir().unwrap();
    let cli = dir.path().join("whisper-cli");
    std::fs::write(&cli, b"fake").unwrap();
    // No sibling yet → nothing.
    assert_eq!(sibling_server_binary(&cli), None);
    let server = dir.path().join(server_file_name());
    std::fs::write(&server, b"fake").unwrap();
    assert_eq!(sibling_server_binary(&cli), Some(server));
    // A CLI path with no parent dir → nothing.
    assert_eq!(sibling_server_binary(Path::new("whisper-cli")), None);
}

#[test]
fn respawn_truth_table() {
    let want_model = Path::new("/models/ggml-base.bin");
    let other_model = Path::new("/models/ggml-small.bin");
    let want_bin = Path::new("/bin/whisper-server");
    let limit = Duration::from_secs(600);
    // Empty slot → spawn.
    assert!(should_respawn(None, want_model, want_bin, limit));
    // Alive, same model + binary, fresh → reuse.
    assert!(!should_respawn(
        Some((want_model, want_bin, true, Duration::from_secs(5))),
        want_model,
        want_bin,
        limit
    ));
    // Dead child → respawn.
    assert!(should_respawn(
        Some((want_model, want_bin, false, Duration::from_secs(5))),
        want_model,
        want_bin,
        limit
    ));
    // Model changed → respawn.
    assert!(should_respawn(
        Some((other_model, want_bin, true, Duration::from_secs(5))),
        want_model,
        want_bin,
        limit
    ));
    // Sat past the idle limit → respawn (lazy reap).
    assert!(should_respawn(
        Some((want_model, want_bin, true, Duration::from_secs(601))),
        want_model,
        want_bin,
        limit
    ));
}

#[test]
fn pool_size_truth_table() {
    // Override wins, clamped to 1..=8.
    assert_eq!(pool_size_for(Some(64), 574, Some(3)), 3);
    assert_eq!(pool_size_for(None, 574, Some(2)), 2);
    assert_eq!(pool_size_for(Some(8192), 574, Some(99)), 8);
    assert_eq!(pool_size_for(Some(8192), 574, Some(0)), 1);
    // Unknown RAM -> 1 (today's single-server behaviour).
    assert_eq!(pool_size_for(None, 574, None), 1);
    assert_eq!(pool_size_for(None, 147, None), 1);
    // Turbo-q5_0: file 574 -> est 903 MB; 8 GB would allow 9 -> cap 4.
    assert_eq!(pool_size_for(Some(8192), 574, None), 4);
    // Base: file ~147 -> est ~327 MB; 8 GB -> cap 4 (and >= 2).
    assert!(pool_size_for(Some(8192), 147, None) >= 2);
    assert_eq!(pool_size_for(Some(8192), 147, None), 4);
    // Little RAM -> 1.
    assert_eq!(pool_size_for(Some(512), 574, None), 1);
    assert_eq!(pool_size_for(Some(1024), 574, None), 1);
    // Mid RAM with turbo: 2048/903 = 2.
    assert_eq!(pool_size_for(Some(2048), 574, None), 2);
}

#[test]
fn grant_meeting_jumps_ahead_of_normal_from_another_bot() {
    let mut q = GrantQueue::default();
    let n = q.enqueue("bot-a".into(), TranscribePriority::Normal);
    let m = q.enqueue("bot-b".into(), TranscribePriority::Meeting);
    assert_eq!(q.pick_next(), Some(m));
    assert_eq!(q.grant_next(), Some((m, "bot-b".to_string())));
    assert_eq!(q.grant_next(), Some((n, "bot-a".to_string())));
    assert!(q.is_empty());
}

#[test]
fn grant_round_robins_between_bots_at_the_same_priority() {
    let mut q = GrantQueue::default();
    // Bot A floods three chunks; bot B has one. Grants must
    // alternate A, B, A, A — B is never starved behind A's flood.
    let a1 = q.enqueue("bot-a".into(), TranscribePriority::Meeting);
    let a2 = q.enqueue("bot-a".into(), TranscribePriority::Meeting);
    let b1 = q.enqueue("bot-b".into(), TranscribePriority::Meeting);
    let a3 = q.enqueue("bot-a".into(), TranscribePriority::Meeting);
    let order: Vec<u64> = std::iter::from_fn(|| q.grant_next().map(|(id, _)| id)).collect();
    assert_eq!(order, vec![a1, b1, a2, a3]);
}

#[test]
fn grant_one_bot_alone_still_progresses_in_fifo_order() {
    let mut q = GrantQueue::default();
    let ids: Vec<u64> = (0..3).map(|_| q.enqueue("solo".into(), TranscribePriority::Normal)).collect();
    let order: Vec<u64> = std::iter::from_fn(|| q.grant_next().map(|(id, _)| id)).collect();
    assert_eq!(order, ids);
    // Removal (grant-timeout path) drops only that waiter.
    let x = q.enqueue("solo".into(), TranscribePriority::Normal);
    let y = q.enqueue("other".into(), TranscribePriority::Normal);
    q.remove(x);
    assert_eq!(q.pick_next(), Some(y));
}

#[test]
fn ctx_default_is_anon_normal() {
    let ctx = TranscribeCtx::default();
    assert_eq!(ctx.bot_id, None);
    assert_eq!(ctx.priority, TranscribePriority::Normal);
}
