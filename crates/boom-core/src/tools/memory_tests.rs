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
    // F1: the block is explicitly labeled as recalled from earlier
    // sessions, not actions performed in this turn.
    assert!(block.contains("Điều bạn nhớ từ các phiên trước"));
    assert!(block.contains("không phải việc bạn vừa làm trong lượt này"));
    // F2: the honesty rule rides with the block — recall must be
    // disclosed, never narrated as a just-performed action.
    assert!(block.contains("đang nhớ lại"));
    assert!(block.contains("vừa thực hiện trong lượt này"));
    assert!(block.find("second fact").unwrap() < block.find("first fact").unwrap());
    let _ = std::fs::remove_file(&path);
}

#[test]
fn prompt_block_sorts_by_timestamp_with_labels_and_conflict_rule() {
    let path = temp_path("sorted");
    let _ = std::fs::remove_file(&path);
    // Stored (insertion) order deliberately disagrees with created_at
    // order, and three facts share one timestamp: the block must sort
    // by created_at descending, ties broken toward the later append.
    let body = r#"{"bot_z":[
        {"id":"m1","text":"middle fact","created_at":1760000000},
        {"id":"m2","text":"oldest fact","created_at":1750000000},
        {"id":"m3","text":"newest fact","created_at":1770000000},
        {"id":"m4","text":"tied older-inserted","created_at":1770000000},
        {"id":"m5","text":"tied newer-inserted","created_at":1770000000}
    ]}"#;
    std::fs::write(&path, body).unwrap();
    let block = memory_prompt_block_at(&path, "bot_z").unwrap();
    let pos = |s: &str| block.find(s).unwrap();
    assert!(pos("tied newer-inserted") < pos("tied older-inserted"));
    assert!(pos("tied older-inserted") < pos("newest fact"));
    assert!(pos("newest fact") < pos("middle fact"));
    assert!(pos("middle fact") < pos("oldest fact"));
    // Every fact line carries a [YYYY-MM-DD HH:MM] local-time label
    // matching its own timestamp.
    let expected = chrono::DateTime::from_timestamp(1_770_000_000, 0)
        .unwrap()
        .with_timezone(&chrono::Local)
        .format("%Y-%m-%d %H:%M")
        .to_string();
    assert!(
        block.contains(&format!("- [{expected}] newest fact")),
        "labelled line missing; block:\n{block}"
    );
    // The conflict rule rides with the block: newest wins on
    // contradiction; uncertainty must be admitted, not silently picked.
    assert!(block.contains("mâu thuẫn nhau"));
    assert!(block.contains("điều mới nhất"));
    assert!(block.contains("chưa chắc thay vì lặng lẽ chọn một cái"));
    let _ = std::fs::remove_file(&path);
}

fn fact(id: &str, text: &str, created_at: i64) -> MemoryFact {
    MemoryFact {
        id: id.to_string(),
        text: text.to_string(),
        created_at,
    }
}

#[test]
fn rank_matches_scattered_tokens_where_substring_fails() {
    // The old substring filter required the whole query string inside
    // one fact; here the query words are scattered across the fact.
    let facts = vec![
        fact("a", "User drinks coffee every morning, always black, never with sugar", 100),
        fact("b", "User likes green tea in the evening", 200),
    ];
    let ranked = rank_facts(&facts, "black coffee sugar");
    assert_eq!(ranked.len(), 1);
    assert_eq!(ranked[0].fact.id, "a");
    assert!(ranked[0].score > 0.99, "all tokens matched: {}", ranked[0].score);
}

#[test]
fn rank_orders_by_overlap_then_recency() {
    let facts = vec![
        fact("full", "coffee black sugar morning ritual", 100),
        fact("one", "coffee with steamed milk", 300),
        fact("two", "black tea and coffee cake", 200),
    ];
    let ranked = rank_facts(&facts, "coffee black sugar");
    let ids: Vec<&str> = ranked.iter().map(|s| s.fact.id.as_str()).collect();
    // More overlap wins over recency: 3 tokens > 2 tokens > 1 token.
    assert_eq!(ids, ["full", "two", "one"]);
    assert!(ranked[0].score > ranked[1].score);
    assert!(ranked[1].score > ranked[2].score);
    // Equal overlap: newest first.
    let tied = vec![
        fact("old", "morning coffee", 100),
        fact("new", "evening coffee", 200),
    ];
    let ranked = rank_facts(&tied, "coffee");
    assert_eq!(ranked.len(), 2);
    assert!((ranked[0].score - ranked[1].score).abs() < 1e-9);
    assert_eq!(ranked[0].fact.id, "new");
}

#[test]
fn rank_phrase_hit_beats_scattered_tokens() {
    let facts = vec![
        fact("scattered", "coffee first, then black bread", 200),
        fact("phrase", "black coffee", 100),
    ];
    let ranked = rank_facts(&facts, "black coffee");
    assert_eq!(ranked.len(), 2);
    // Same token overlap; the exact phrase wins despite being older.
    assert_eq!(ranked[0].fact.id, "phrase");
    assert!(ranked[0].score > ranked[1].score);
}

#[test]
fn rank_folds_vietnamese_diacritics_both_ways() {
    // Diacritic folding IS handled (see fold_char): an undiacritized
    // query matches diacritized facts and vice versa.
    let facts = vec![
        fact("vn", "Sơn thích cà phê đen không đường", 100),
        fact("en", "User answers email in the morning", 200),
    ];
    let ranked = rank_facts(&facts, "ca phe den");
    assert_eq!(ranked.len(), 1);
    assert_eq!(ranked[0].fact.id, "vn");
    // Reverse direction: diacritized query, plain fact text.
    let facts = vec![fact("plain", "User uong ca phe moi sang", 100)];
    let ranked = rank_facts(&facts, "cà phê");
    assert_eq!(ranked.len(), 1);
    assert_eq!(ranked[0].fact.id, "plain");
}

#[test]
fn rank_returns_empty_when_nothing_matches() {
    let facts = vec![fact("a", "User prefers dark mode", 100)];
    assert!(rank_facts(&facts, "helicopter maintenance").is_empty());
    assert!(rank_facts(&facts, "").is_empty());
    assert!(rank_facts(&[], "dark mode").is_empty());
}

#[test]
fn rejects_empty_and_overlong_facts() {
    let path = temp_path("reject");
    let _ = std::fs::remove_file(&path);
    assert!(add_fact_at(&path, "bot_y", "   ").is_err());
    assert!(add_fact_at(&path, "bot_y", &"x".repeat(MAX_FACT_CHARS + 1)).is_err());
    let _ = std::fs::remove_file(&path);
}
