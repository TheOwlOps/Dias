use super::*;

fn temp_home(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "dias-brief-test-{}-{}",
        std::process::id(),
        tag
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

// -- directory naming -------------------------------------------------

#[test]
fn safe_bot_ids_pass_through_unchanged() {
    // The server-generated shape: bot_<epoch>_<pid>_<counter>.
    assert_eq!(bot_dir_name("bot_1792642062_7942_310940719"), "bot_1792642062_7942_310940719");
    assert_eq!(bot_dir_name("default"), "default");
    assert_eq!(bot_dir_name("a.b-c_d"), "a.b-c_d");
}

#[test]
fn unsafe_bot_ids_are_cleaned_and_hash_suffixed() {
    // Runs of unsafe chars collapse to a single underscore (sidecar parity).
    let name = bot_dir_name("my bot/x");
    assert!(name.starts_with("my_bot_x-"), "got {name}");
    assert_eq!(name.len(), "my_bot_x-".len() + 8);
    // Distinct hostile ids never collide and never traverse.
    assert_ne!(bot_dir_name("../evil"), bot_dir_name("..evil"));
    for hostile in ["../evil", "..", ".", "", "/etc/passwd", "a/../../b"] {
        let path = brief_path_at(Path::new("/home-x"), hostile);
        assert!(
            path.starts_with(Path::new("/home-x").join("bots")),
            "id {hostile:?} escaped: {path:?}"
        );
        assert!(!path.components().any(|c| c.as_os_str() == ".."));
    }
}

// -- prompt block ------------------------------------------------------

#[test]
fn prompt_block_absent_without_a_brief() {
    let home = temp_home("absent");
    assert!(brief_prompt_block_at(&home, "bot_a").is_none());
    // A whitespace-only file steers nothing: also absent.
    write_brief_at(&brief_path_at(&home, "bot_a"), "  \n \n").unwrap();
    assert!(brief_prompt_block_at(&home, "bot_a").is_none());
}

#[test]
fn prompt_block_carries_header_and_content() {
    let home = temp_home("present");
    write_brief_at(
        &brief_path_at(&home, "bot_a"),
        "Vai trò: trợ lý nghiên cứu.\nLuôn trả lời tiếng Việt.",
    )
    .unwrap();
    let block = brief_prompt_block_at(&home, "bot_a").unwrap();
    assert!(block.starts_with("## Brief thường trực của bot này (BRIEF.md)"));
    assert!(block.contains("Vai trò: trợ lý nghiên cứu."));
    assert!(block.contains("Luôn trả lời tiếng Việt."));
    assert!(!block.contains("truncated"));
    // Another bot's directory is a different brief.
    assert!(brief_prompt_block_at(&home, "bot_b").is_none());
}

#[test]
fn prompt_block_caps_an_overlong_hand_edited_file() {
    let home = temp_home("cap");
    let long = "x".repeat(MAX_BRIEF_CHARS + 500);
    write_brief_at(&brief_path_at(&home, "bot_a"), &long).unwrap();
    let block = brief_prompt_block_at(&home, "bot_a").unwrap();
    assert!(block.contains("brief truncated"));
    // Header + exactly MAX_BRIEF_CHARS of content + marker.
    assert_eq!(block.matches('x').count(), MAX_BRIEF_CHARS);
}

// -- bot_brief tool logic ----------------------------------------------

#[test]
fn tool_get_set_clear_roundtrip() {
    let home = temp_home("roundtrip");
    // Get before anything exists.
    let out = run_bot_brief(&home, "bot_a", &serde_json::json!({ "action": "get" })).unwrap();
    assert_eq!(out["exists"], false);
    assert_eq!(out["chars"], 0);
    // Set.
    let out = run_bot_brief(
        &home,
        "bot_a",
        &serde_json::json!({ "action": "set", "content": "Be brief. Be honest." }),
    )
    .unwrap();
    assert_eq!(out["saved"], true);
    assert_eq!(out["chars"], 20);
    // The file is on disk at the documented location.
    let path = home.join("bots").join("bot_a").join("BRIEF.md");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "Be brief. Be honest.");
    // Get reads it back.
    let out = run_bot_brief(&home, "bot_a", &serde_json::json!({ "action": "get" })).unwrap();
    assert_eq!(out["exists"], true);
    assert_eq!(out["content"], "Be brief. Be honest.");
    // Set with empty content clears.
    let out = run_bot_brief(
        &home,
        "bot_a",
        &serde_json::json!({ "action": "set", "content": "   " }),
    )
    .unwrap();
    assert_eq!(out["saved"], false);
    assert_eq!(out["cleared"], true);
    assert!(!path.exists());
    // Clearing again reports there was nothing to clear.
    let out = run_bot_brief(
        &home,
        "bot_a",
        &serde_json::json!({ "action": "set", "content": "" }),
    )
    .unwrap();
    assert_eq!(out["cleared"], false);
    // Per-bot isolation: bot_b never saw bot_a's brief.
    let out = run_bot_brief(&home, "bot_b", &serde_json::json!({ "action": "get" })).unwrap();
    assert_eq!(out["exists"], false);
}

#[test]
fn tool_set_rejects_overlong_and_unknown_action() {
    let home = temp_home("reject");
    let long = "y".repeat(MAX_BRIEF_CHARS + 1);
    let err = run_bot_brief(
        &home,
        "bot_a",
        &serde_json::json!({ "action": "set", "content": long }),
    )
    .unwrap_err();
    assert!(format!("{err}").contains("too long"), "got {err}");
    // Nothing was written.
    assert!(read_brief_at(&brief_path_at(&home, "bot_a")).is_none());
    let err = run_bot_brief(&home, "bot_a", &serde_json::json!({ "action": "delete" }))
        .unwrap_err();
    assert!(format!("{err}").contains("unknown action"), "got {err}");
}

#[test]
fn tool_set_accepts_exactly_max_chars() {
    let home = temp_home("maxchars");
    let exact = "z".repeat(MAX_BRIEF_CHARS);
    let out = run_bot_brief(
        &home,
        "bot_a",
        &serde_json::json!({ "action": "set", "content": exact }),
    )
    .unwrap();
    assert_eq!(out["saved"], true);
    assert_eq!(out["chars"], MAX_BRIEF_CHARS as u64);
    // And the injected block shows it whole (no truncation marker).
    let block = brief_prompt_block_at(&home, "bot_a").unwrap();
    assert!(!block.contains("truncated"));
}
