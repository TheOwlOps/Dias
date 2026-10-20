use super::*;

fn temp_path(tag: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "boom-memory-test-{}-{}.json",
        std::process::id(),
        tag
    ))
}

#[test]
fn add_list_remove_roundtrip() {
    let path = temp_path("roundtrip");
    let _ = std::fs::remove_file(&path);
    let f1 = add_fact_at(&path, "bot_a", "User prefers dark mode").unwrap();
    let f2 = add_fact_at(&path, "bot_a", "User's project is called Boom").unwrap();
    add_fact_at(&path, "bot_b", "Someone else's fact").unwrap();
    assert_ne!(f1.id, f2.id);
    let facts = facts_at(&path, "bot_a");
    assert_eq!(facts.len(), 2);
    // Dedup: saving the same text again returns the existing fact.
    let dup = add_fact_at(&path, "bot_a", "User prefers dark mode").unwrap();
    assert_eq!(dup.id, f1.id);
    assert_eq!(facts_at(&path, "bot_a").len(), 2);
    // Remove.
    assert!(remove_fact_at(&path, "bot_a", &f1.id).unwrap());
    assert!(!remove_fact_at(&path, "bot_a", &f1.id).unwrap());
    assert_eq!(facts_at(&path, "bot_a").len(), 1);
    // Other bot untouched.
    assert_eq!(facts_at(&path, "bot_b").len(), 1);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn prompt_block_lists_newest_first_and_caps() {
    let path = temp_path("block");
    let _ = std::fs::remove_file(&path);
    assert!(memory_prompt_block_at(&path, "bot_x").is_none());
    add_fact_at(&path, "bot_x", "first fact").unwrap();
    add_fact_at(&path, "bot_x", "second fact").unwrap();
    let block = memory_prompt_block_at(&path, "bot_x").unwrap();
    assert!(block.contains("long-term memory"));
    assert!(block.find("second fact").unwrap() < block.find("first fact").unwrap());
    let _ = std::fs::remove_file(&path);
}

#[test]
fn rejects_empty_and_overlong_facts() {
    let path = temp_path("reject");
    let _ = std::fs::remove_file(&path);
    assert!(add_fact_at(&path, "bot_y", "   ").is_err());
    assert!(add_fact_at(&path, "bot_y", &"x".repeat(MAX_FACT_CHARS + 1)).is_err());
    let _ = std::fs::remove_file(&path);
}
