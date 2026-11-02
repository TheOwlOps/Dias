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

// -- batch extraction store (post-compact memory promotion) ----------

#[test]
fn extracted_facts_skip_exact_folded_and_whitespace_duplicates() {
    let path = temp_path("extract-exact");
    let _ = std::fs::remove_file(&path);
    add_fact_at(&path, "bot_a", "Người dùng thích cà phê đen").unwrap();
    let stored = add_extracted_facts_at(
        &path,
        "bot_a",
        &[
            "Người dùng thích cà phê đen".to_string(), // exact
            "nguoi dung thich ca phe den".to_string(), // diacritic-folded exact
            "Người dùng thích   cà phê đen".to_string(), // whitespace variant
            "Người dùng đang xây dự án Boom".to_string(), // genuinely new
        ],
        5,
    );
    assert_eq!(stored, 1);
    let facts = facts_at(&path, "bot_a");
    assert_eq!(facts.len(), 2);
    assert!(facts.iter().any(|f| f.text.contains("Boom")));
    // Dedupe is per-bot: the same candidate is new for another bot.
    let stored_b = add_extracted_facts_at(
        &path,
        "bot_b",
        &["Người dùng thích cà phê đen".to_string()],
        5,
    );
    assert_eq!(stored_b, 1);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn extracted_facts_skip_near_duplicates_but_keep_new_detail() {
    let path = temp_path("extract-near");
    let _ = std::fs::remove_file(&path);
    add_fact_at(
        &path,
        "bot_a",
        "User prefers black coffee without sugar in the morning",
    )
    .unwrap();
    let stored = add_extracted_facts_at(
        &path,
        "bot_a",
        &[
            // One token changed in a 9-token fact: Jaccard 8/10 ≥ 0.75.
            "User prefers black coffee without sugar in the evening".to_string(),
            // Same topic words, genuinely different fact: Jaccard 0.5.
            "User prefers tea in the morning".to_string(),
        ],
        5,
    );
    assert_eq!(stored, 1);
    let facts = facts_at(&path, "bot_a");
    assert_eq!(facts.len(), 2);
    assert!(facts.iter().any(|f| f.text.contains("tea")));
    let _ = std::fs::remove_file(&path);
}

#[test]
fn extracted_facts_dedupe_within_batch_respect_cap_and_reject_junk() {
    let path = temp_path("extract-batch");
    let _ = std::fs::remove_file(&path);
    // Dup-heavy batch (an eager extractor repeating itself), plus
    // blank/overlong junk, plus enough distinct facts to hit the cap.
    let candidates: Vec<String> = vec![
        "User likes green tea".to_string(),
        "User likes green tea".to_string(),
        "user likes green tea".to_string(),
        "   ".to_string(),
        "x".repeat(MAX_FACT_CHARS + 1),
        "The project roadmap ships in March".to_string(),
        "Anna leads the design team".to_string(),
        "Deployments happen every Friday afternoon".to_string(),
        "The office is in District 1".to_string(),
        "Budget reviews are quarterly events".to_string(),
    ];
    let stored = add_extracted_facts_at(&path, "bot_a", &candidates, 5);
    assert_eq!(stored, 5, "3 dups + blank + overlong skipped, cap 5");
    assert_eq!(facts_at(&path, "bot_a").len(), 5);
    // A second identical batch stores only the one fact that
    // missed the cap the first time — everything else is now a dup.
    let again = add_extracted_facts_at(&path, "bot_a", &candidates, 5);
    assert_eq!(again, 1);
    assert_eq!(facts_at(&path, "bot_a").len(), 6);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn user_location_kv_round_trip() {
    // Temp SQLite DB (same Storage the server uses), NOT the memory JSON.
    let dir = std::env::temp_dir().join(format!(
        "boom-userloc-test-{}-roundtrip",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("boom.db");
    // Absent DB file -> no location, and reading must not create one.
    assert!(read_user_location_at(&db).is_none());
    write_user_location_at(&db, Some("123 Nguyễn Huệ, Quận 1, TP.HCM")).unwrap();
    assert_eq!(
        read_user_location_at(&db).as_deref(),
        Some("123 Nguyễn Huệ, Quận 1, TP.HCM")
    );
    // The value really lives under the documented kv key.
    let storage = crate::storage::Storage::open(&db).unwrap();
    assert_eq!(
        storage
            .kv()
            .get(crate::storage::USER_LOCATION_KEY)
            .unwrap()
            .as_deref(),
        Some("123 Nguyễn Huệ, Quận 1, TP.HCM")
    );
    // Overwrite replaces; None clears back to unset.
    write_user_location_at(&db, Some("45 Lê Lợi, Quận 1")).unwrap();
    assert_eq!(read_user_location_at(&db).as_deref(), Some("45 Lê Lợi, Quận 1"));
    write_user_location_at(&db, None).unwrap();
    assert!(read_user_location_at(&db).is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn user_location_prompt_block_set_and_unset() {
    let set = user_location_prompt_block(Some("123 Nguyễn Huệ, Quận 1"));
    assert!(set.contains("123 Nguyễn Huệ, Quận 1"), "got: {set}");
    assert!(set.contains("do NOT ask for their location again"), "got: {set}");
    assert!(set.contains("set_user_location"), "got: {set}");
    // A mere search anchor must never be saved as the user's location.
    assert!(set.contains("NOT the user's location"), "got: {set}");

    let unset = user_location_prompt_block(None);
    assert!(unset.contains("NOT set yet"), "got: {unset}");
    assert!(unset.contains("ask ONCE"), "got: {unset}");
    assert!(unset.contains("set_user_location"), "got: {unset}");
    assert!(unset.contains("do not save it"), "got: {unset}");
    // Blank counts as unset.
    assert!(user_location_prompt_block(Some("  ")).contains("NOT set yet"));
}
