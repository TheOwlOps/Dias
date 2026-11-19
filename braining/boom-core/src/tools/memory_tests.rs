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
    // The unset path must try auto-detection BEFORE asking.
    assert!(unset.contains("get_current_location"), "got: {unset}");
    assert!(unset.contains("FIRST call get_current_location"), "got: {unset}");
    // Blank counts as unset.
    assert!(user_location_prompt_block(Some("  ")).contains("NOT set yet"));
}

fn sample_auto(source: &str, detected_at: i64) -> crate::storage::UserLocationAuto {
    crate::storage::UserLocationAuto {
        label: Some("Ho Chi Minh City, Vietnam".to_string()),
        lat: Some(10.762622),
        lon: Some(106.660172),
        source: source.to_string(),
        accuracy_m: None,
        accuracy_label: crate::tools::geolocate::IP_ACCURACY_LABEL.to_string(),
        detected_at,
    }
}

#[test]
fn user_location_auto_kv_round_trip() {
    let dir = std::env::temp_dir().join(format!(
        "boom-userloc-test-{}-auto",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("boom.db");
    // Absent DB file -> no record.
    assert!(read_user_location_auto_at(&db).is_none());

    let record = sample_auto("auto-ip", 1_760_000_000);
    write_user_location_auto_at(&db, Some(&record)).unwrap();
    assert_eq!(read_user_location_auto_at(&db), Some(record.clone()));
    // The value really lives under the documented kv key, as JSON.
    let storage = crate::storage::Storage::open(&db).unwrap();
    let raw = storage
        .kv()
        .get(crate::storage::USER_LOCATION_AUTO_KEY)
        .unwrap()
        .expect("raw auto key present");
    assert!(raw.contains("\"source\":\"auto-ip\""), "raw: {raw}");
    assert!(raw.contains("\"detected_at\":1760000000"), "raw: {raw}");

    // Overwrite replaces; None clears back to never-detected.
    let newer = sample_auto("auto-browser", 1_760_000_100);
    write_user_location_auto_at(&db, Some(&newer)).unwrap();
    assert_eq!(read_user_location_auto_at(&db), Some(newer));
    write_user_location_auto_at(&db, None).unwrap();
    assert!(read_user_location_auto_at(&db).is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn user_location_auto_enabled_flag_defaults_on() {
    let dir = std::env::temp_dir().join(format!(
        "boom-userloc-test-{}-auto-enabled",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("boom.db");
    // Absent DB file AND absent key both mean ENABLED.
    assert!(read_user_location_auto_enabled_at(&db));
    write_user_location_auto_enabled_at(&db, false).unwrap();
    assert!(!read_user_location_auto_enabled_at(&db));
    // The raw stored form is the documented "0"/"1".
    let storage = crate::storage::Storage::open(&db).unwrap();
    assert_eq!(
        storage
            .kv()
            .get(crate::storage::USER_LOCATION_AUTO_ENABLED_KEY)
            .unwrap()
            .as_deref(),
        Some("0")
    );
    write_user_location_auto_enabled_at(&db, true).unwrap();
    assert!(read_user_location_auto_enabled_at(&db));
    assert_eq!(
        storage
            .kv()
            .get(crate::storage::USER_LOCATION_AUTO_ENABLED_KEY)
            .unwrap()
            .as_deref(),
        Some("1")
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn user_location_prompt_block_auto_case_and_precedence() {
    let auto = sample_auto("auto-ip", now_secs());
    // Manual unset + auto present: the block states the auto location
    // WITH source + accuracy, framed as a coarse city-level anchor.
    let auto_block = user_location_prompt_block_with_auto(None, Some(&auto));
    assert!(auto_block.contains("auto-detected"), "got: {auto_block}");
    assert!(auto_block.contains("Ho Chi Minh City, Vietnam"), "got: {auto_block}");
    assert!(auto_block.contains("auto-ip"), "got: {auto_block}");
    assert!(
        auto_block.contains(crate::tools::geolocate::IP_ACCURACY_LABEL),
        "got: {auto_block}"
    );
    assert!(auto_block.contains("city-level"), "got: {auto_block}");
    assert!(auto_block.contains("never present it as the user's exact street address"), "got: {auto_block}");
    // Manual stated location beats auto entirely: the auto label
    // must not even appear.
    let manual_block =
        user_location_prompt_block_with_auto(Some("123 Nguyễn Huệ, Quận 1"), Some(&auto));
    assert!(manual_block.contains("123 Nguyễn Huệ, Quận 1"), "got: {manual_block}");
    assert!(!manual_block.contains("Ho Chi Minh City"), "got: {manual_block}");
    assert!(!manual_block.contains("auto-detected"), "got: {manual_block}");
    // Neither: the detection-first unset text.
    let neither = user_location_prompt_block_with_auto(None, None);
    assert!(neither.contains("NOT set yet"), "got: {neither}");
    assert!(neither.contains("get_current_location"), "got: {neither}");
}

#[test]
fn user_location_prompt_block_flags_stale_auto_record() {
    // Freshness mirrors the get_current_location cascade (fresh =
    // age ≤ AUTO_LOCATION_FRESH_SECS, served plainly; older = served
    // only flagged stale:true). The prompt block must follow suit:
    // a fresh record carries NO stale marker; a stale one is still
    // presented (last-resort anchor) but explicitly flagged with a
    // refresh-before-relying instruction — never as a fresh fix.
    let now = now_secs();

    let fresh = sample_auto("auto-ip", now - AUTO_LOCATION_FRESH_SECS + 60);
    let fresh_block = user_location_prompt_block_with_auto(None, Some(&fresh));
    assert!(fresh_block.contains("auto-detected"), "got: {fresh_block}");
    assert!(fresh_block.contains("Ho Chi Minh City, Vietnam"), "got: {fresh_block}");
    assert!(!fresh_block.contains("STALE"), "got: {fresh_block}");

    let stale = sample_auto("auto-ip", now - AUTO_LOCATION_FRESH_SECS - 3600);
    let stale_block = user_location_prompt_block_with_auto(None, Some(&stale));
    assert!(stale_block.contains("STALE"), "got: {stale_block}");
    assert!(
        stale_block.contains("over 24 hours old"),
        "got: {stale_block}"
    );
    assert!(
        stale_block.contains("FIRST call get_current_location"),
        "got: {stale_block}"
    );
    // The stale anchor itself is still there — flagged, not withheld.
    assert!(
        stale_block.contains("Ho Chi Minh City, Vietnam"),
        "got: {stale_block}"
    );
}

// --- get_current_location cascade, over fake sources (no network,
// no sidecar) -------------------------------------------------------

struct FakeSources {
    manual: Option<String>,
    auto: Option<crate::storage::UserLocationAuto>,
    enabled: bool,
    browser: Option<BrowserFix>,
    ip: Option<crate::tools::geolocate::IpLocation>,
    reverse: Option<String>,
    browser_calls: std::sync::atomic::AtomicUsize,
    ip_calls: std::sync::atomic::AtomicUsize,
    stored: std::sync::Mutex<Vec<crate::storage::UserLocationAuto>>,
}

impl FakeSources {
    fn new() -> Self {
        Self {
            manual: None,
            auto: None,
            enabled: true,
            browser: None,
            ip: None,
            reverse: None,
            browser_calls: std::sync::atomic::AtomicUsize::new(0),
            ip_calls: std::sync::atomic::AtomicUsize::new(0),
            stored: std::sync::Mutex::new(Vec::new()),
        }
    }
    fn calls(counter: &std::sync::atomic::AtomicUsize) -> usize {
        counter.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl LocationSources for FakeSources {
    fn manual_location(&self) -> Option<String> {
        self.manual.clone()
    }
    fn auto_record(&self) -> Option<crate::storage::UserLocationAuto> {
        self.auto.clone()
    }
    fn auto_enabled(&self) -> bool {
        self.enabled
    }
    fn store_auto(&self, record: &crate::storage::UserLocationAuto) {
        self.stored.lock().unwrap().push(record.clone());
    }
    fn browser_probe(
        &self,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<BrowserFix>> + Send + '_>> {
        Box::pin(async move {
            self.browser_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.browser.clone()
        })
    }
    fn ip_lookup(
        &self,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = Option<crate::tools::geolocate::IpLocation>>
                + Send
                + '_,
        >,
    > {
        Box::pin(async move {
            self.ip_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.ip.clone()
        })
    }
    fn reverse_geocode(
        &self,
        _lat: f64,
        _lon: f64,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<String>> + Send + '_>> {
        Box::pin(async move { self.reverse.clone() })
    }
}

const CASCADE_NOW: i64 = 1_760_000_000;

#[tokio::test]
async fn cascade_manual_wins_over_everything() {
    let mut fake = FakeSources::new();
    fake.manual = Some("123 Nguyễn Huệ, Quận 1".to_string());
    fake.auto = Some(sample_auto("auto-ip", CASCADE_NOW));
    fake.browser = Some(BrowserFix {
        lat: 10.0,
        lon: 106.0,
        accuracy_m: Some(20.0),
    });
    let out = resolve_current_location(&fake, CASCADE_NOW).await;
    assert_eq!(out["found"], true);
    assert_eq!(out["location"], "123 Nguyễn Huệ, Quận 1");
    assert_eq!(out["source"], "explicit");
    assert_eq!(out["accuracy"], "user-stated");
    // No live source consulted, nothing stored.
    assert_eq!(FakeSources::calls(&fake.browser_calls), 0);
    assert_eq!(FakeSources::calls(&fake.ip_calls), 0);
    assert!(fake.stored.lock().unwrap().is_empty());
}

#[tokio::test]
async fn cascade_disabled_returns_not_found_despite_stored_auto() {
    let mut fake = FakeSources::new();
    fake.enabled = false;
    fake.auto = Some(sample_auto("auto-ip", CASCADE_NOW));
    fake.browser = Some(BrowserFix {
        lat: 10.0,
        lon: 106.0,
        accuracy_m: None,
    });
    fake.ip = Some(crate::tools::geolocate::IpLocation {
        label: "Somewhere".to_string(),
        lat: 1.0,
        lon: 2.0,
    });
    let out = resolve_current_location(&fake, CASCADE_NOW).await;
    assert_eq!(out["found"], false);
    assert_eq!(out["auto_enabled"], false);
    assert_eq!(FakeSources::calls(&fake.browser_calls), 0);
    assert_eq!(FakeSources::calls(&fake.ip_calls), 0);
    assert!(fake.stored.lock().unwrap().is_empty());
}

#[tokio::test]
async fn cascade_fresh_auto_served_without_live_sources() {
    let mut fake = FakeSources::new();
    // One hour old: fresh (<= 24h).
    fake.auto = Some(sample_auto("auto-os", CASCADE_NOW - 3600));
    fake.browser = Some(BrowserFix {
        lat: 10.0,
        lon: 106.0,
        accuracy_m: None,
    });
    let out = resolve_current_location(&fake, CASCADE_NOW).await;
    assert_eq!(out["found"], true);
    assert_eq!(out["source"], "auto-os");
    assert_eq!(out["location"], "Ho Chi Minh City, Vietnam");
    assert_eq!(out["age_seconds"], 3600);
    assert!(out.get("stale").is_none());
    assert_eq!(FakeSources::calls(&fake.browser_calls), 0);
    assert_eq!(FakeSources::calls(&fake.ip_calls), 0);
}

#[tokio::test]
async fn cascade_browser_success_stores_auto_browser() {
    let mut fake = FakeSources::new();
    fake.browser = Some(BrowserFix {
        lat: 10.776,
        lon: 106.701,
        accuracy_m: Some(65.0),
    });
    fake.reverse = Some("Phường Bến Nghé, Quận 1, TP.HCM".to_string());
    let out = resolve_current_location(&fake, CASCADE_NOW).await;
    assert_eq!(out["found"], true);
    assert_eq!(out["source"], "auto-browser");
    assert_eq!(out["location"], "Phường Bến Nghé, Quận 1, TP.HCM");
    assert_eq!(out["accuracy"], "browser geolocation (±65 m)");
    assert_eq!(out["age_seconds"], 0);
    assert_eq!(FakeSources::calls(&fake.ip_calls), 0);
    let stored = fake.stored.lock().unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].source, "auto-browser");
    assert_eq!(stored[0].accuracy_m, Some(65.0));
    assert_eq!(stored[0].detected_at, CASCADE_NOW);
}

#[tokio::test]
async fn cascade_ip_fallback_stores_auto_ip_with_exact_coarse_label() {
    let mut fake = FakeSources::new();
    fake.ip = Some(crate::tools::geolocate::IpLocation {
        label: "Da Nang, Vietnam".to_string(),
        lat: 16.047,
        lon: 108.206,
    });
    let out = resolve_current_location(&fake, CASCADE_NOW).await;
    assert_eq!(out["found"], true);
    assert_eq!(out["source"], "auto-ip");
    assert_eq!(out["location"], "Da Nang, Vietnam");
    assert_eq!(
        out["accuracy"],
        "coarse (city-level, from IP — not a street address)"
    );
    assert_eq!(FakeSources::calls(&fake.browser_calls), 1);
    let stored = fake.stored.lock().unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].source, "auto-ip");
    assert_eq!(
        stored[0].accuracy_label,
        crate::tools::geolocate::IP_ACCURACY_LABEL
    );
}

#[tokio::test]
async fn cascade_stale_only_record_returned_flagged_stale() {
    let mut fake = FakeSources::new();
    // 25 hours old: past the fresh window, and no live source answers.
    fake.auto = Some(sample_auto("auto-browser", CASCADE_NOW - 25 * 3600));
    let out = resolve_current_location(&fake, CASCADE_NOW).await;
    assert_eq!(out["found"], true);
    assert_eq!(out["stale"], true);
    assert_eq!(out["age_seconds"], 25 * 3600);
    assert_eq!(out["source"], "auto-browser");
    assert_eq!(FakeSources::calls(&fake.browser_calls), 1);
    assert_eq!(FakeSources::calls(&fake.ip_calls), 1);
}

#[tokio::test]
async fn cascade_empty_returns_not_found_with_tried_list() {
    let fake = FakeSources::new();
    let out = resolve_current_location(&fake, CASCADE_NOW).await;
    assert_eq!(out["found"], false);
    let tried = out["tried"].as_array().expect("tried list present");
    assert_eq!(tried.len(), 2);
    assert!(fake.stored.lock().unwrap().is_empty());
}

#[test]
fn concurrent_adds_never_lose_facts() {
    // Store-race repro (audit V1): tool calls in one model step run
    // concurrently (parallel_tools defaults on). remember_fact xN in
    // one step — the exact shape that lost lessons live — must ALL
    // land: add_fact_at is an unlocked load→mutate→save of the ONE
    // shared bot_memory.json, so parallel writers each load the same
    // snapshot and the last save drops the others.
    let path = temp_path("concurrent");
    let _ = std::fs::remove_file(&path);
    const THREADS: usize = 8;
    const PER_THREAD: usize = 5;
    std::thread::scope(|scope| {
        for t in 0..THREADS {
            let path = &path;
            scope.spawn(move || {
                for i in 0..PER_THREAD {
                    // Texts must be token-DISSIMILAR (unique vocabulary
                    // per write) so no dedupe path can mask the race.
                    add_fact_at(
                        path,
                        "bot_race",
                        &format!(
                            "fact{t}alpha word{t}bravo item{i}charlie token{t}delta case{i}echo marker{t}x{i}foxtrot detail"
                        ),
                    )
                    .unwrap();
                }
            });
        }
    });
    let facts = facts_at(&path, "bot_race");
    assert_eq!(
        facts.len(),
        THREADS * PER_THREAD,
        "every concurrent fact write must persist"
    );
    let _ = std::fs::remove_file(&path);
}

// ---------------------------------------------------------------------------
// Q6-A — card scrubbing on the memory write/read paths + boot sweep.
// Test card numbers are the networks' public test numbers, never real.
// ---------------------------------------------------------------------------

const Q6A_VISA: &str = "4111111111111111";
const Q6A_MC: &str = "5555555555554444";
const Q6A_AMEX: &str = "378282246310005";

#[test]
fn write_path_stores_marker_not_card_number() {
    let path = temp_path("q6a-write");
    let _ = std::fs::remove_file(&path);
    let fact = add_fact_at(
        &path,
        "bot_q6a",
        &format!("thẻ visa của tôi là {Q6A_VISA} hết hạn 12/28 cvv 123"),
    )
    .unwrap();
    assert_eq!(
        fact.text,
        "thẻ visa của tôi là [REDACTED:card_number] hết hạn [REDACTED:card_expiry] cvv [REDACTED:card_cvv]"
    );
    // Read the file directly, not through any tool output: the raw
    // digits must not be on disk at all.
    let raw = std::fs::read_to_string(&path).unwrap();
    assert!(!raw.contains(Q6A_VISA), "card digits leaked to disk");
    assert!(!raw.contains("12/28"), "expiry leaked to disk");
    assert!(raw.contains("[REDACTED:card_number]"));
    assert!(raw.contains("[REDACTED:card_expiry]"));
    assert!(raw.contains("[REDACTED:card_cvv]"));
    let _ = std::fs::remove_file(&path);
}

#[test]
fn write_path_dedupe_uses_scrubbed_text() {
    let path = temp_path("q6a-write-dedupe");
    let _ = std::fs::remove_file(&path);
    let first = add_fact_at(&path, "bot_q6a", &format!("thẻ {Q6A_VISA}")).unwrap();
    // Same number, different grouping: scrubs to the same text, so
    // it dedupes instead of storing a second fact.
    let dup = add_fact_at(&path, "bot_q6a", "thẻ 4111 1111 1111 1111").unwrap();
    assert_eq!(dup.id, first.id);
    assert_eq!(facts_at(&path, "bot_q6a").len(), 1);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn extracted_facts_path_is_scrubbed_via_add_fact() {
    let path = temp_path("q6a-extracted");
    let _ = std::fs::remove_file(&path);
    let stored = add_extracted_facts_at(
        &path,
        "bot_q6a",
        &[
            format!("thẻ master {Q6A_MC}"),
            format!("amex {Q6A_AMEX} hết hạn 01/30"),
        ],
        5,
    );
    assert_eq!(stored, 2);
    let raw = std::fs::read_to_string(&path).unwrap();
    assert!(!raw.contains(Q6A_MC));
    assert!(!raw.contains(Q6A_AMEX));
    assert!(!raw.contains("01/30"));
    assert_eq!(facts_at(&path, "bot_q6a").len(), 2);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn prompt_block_and_fact_json_scrub_legacy_dirty_facts() {
    let path = temp_path("q6a-read");
    let _ = std::fs::remove_file(&path);
    // Plant a dirty file directly, as an older build would have
    // written it — bypassing the (now scrubbing) write path.
    let body = format!(
        r#"{{"bot_q6a":[{{"id":"m1","text":"thẻ visa {Q6A_VISA} hết hạn 12/28","created_at":1760000000}}]}}"#
    );
    std::fs::write(&path, body).unwrap();
    // Prompt block (model-facing): marker in, digits out.
    let block = memory_prompt_block_at(&path, "bot_q6a").unwrap();
    assert!(block.contains("[REDACTED:card_number]"));
    assert!(block.contains("[REDACTED:card_expiry]"));
    assert!(!block.contains(Q6A_VISA));
    assert!(!block.contains("12/28"));
    // fact_json (the recall_facts / remember_fact funnel): same.
    let facts = facts_at(&path, "bot_q6a");
    assert_eq!(facts.len(), 1);
    let v = fact_json(&facts[0]);
    assert_eq!(v["id"], "m1");
    assert_eq!(v["created_at"], 1760000000);
    assert_eq!(
        v["text"],
        "thẻ visa [REDACTED:card_number] hết hạn [REDACTED:card_expiry]"
    );
    let _ = std::fs::remove_file(&path);
}

#[test]
fn sweep_repairs_dirty_fact_and_leaves_clean_entry_identical() {
    let path = temp_path("q6a-sweep");
    let _ = std::fs::remove_file(&path);
    let body = format!(
        r#"{{"bot_q6a":[
            {{"id":"dirty","text":"thẻ visa {Q6A_VISA} hết hạn 12/28 cvv 123","created_at":1760000000}},
            {{"id":"clean","text":"User thích cà phê đen","created_at":1760000100}}
        ],
        "bot_other":[
            {{"id":"other-clean","text":"User based in Da Nang","created_at":1760000200}}
        ]}}"#
    );
    std::fs::write(&path, &body).unwrap();
    let clean_before = facts_at(&path, "bot_q6a")
        .into_iter()
        .find(|f| f.id == "clean")
        .unwrap();
    let (scanned, changed) = sweep_memory_file_at(&path);
    assert_eq!(scanned, 3);
    assert_eq!(changed, 1);
    // Dirty entry scrubbed, id/timestamp kept.
    let after = facts_at(&path, "bot_q6a");
    let dirty = after.iter().find(|f| f.id == "dirty").unwrap();
    assert_eq!(
        dirty.text,
        "thẻ visa [REDACTED:card_number] hết hạn [REDACTED:card_expiry] cvv [REDACTED:card_cvv]"
    );
    assert_eq!(dirty.created_at, 1760000000);
    // Clean entries byte-identical: same id/text/timestamp, and the
    // raw file still carries their exact original text.
    let clean_after = after.iter().find(|f| f.id == "clean").unwrap();
    assert_eq!(clean_after.text, clean_before.text);
    assert_eq!(clean_after.created_at, clean_before.created_at);
    let raw = std::fs::read_to_string(&path).unwrap();
    assert!(raw.contains("User thích cà phê đen"));
    assert!(raw.contains("User based in Da Nang"));
    assert!(!raw.contains(Q6A_VISA));
    // Second sweep: nothing left to change.
    let (scanned2, changed2) = sweep_memory_file_at(&path);
    assert_eq!((scanned2, changed2), (3, 0));
    let _ = std::fs::remove_file(&path);
}

#[test]
fn sweep_leaves_clean_file_byte_identical() {
    let path = temp_path("q6a-sweep-clean");
    let _ = std::fs::remove_file(&path);
    add_fact_at(&path, "bot_q6a", "User thích cà phê đen").unwrap();
    add_fact_at(&path, "bot_q6a", "sđt 0901234567").unwrap();
    let before = std::fs::read(&path).unwrap();
    let (scanned, changed) = sweep_memory_file_at(&path);
    assert_eq!((scanned, changed), (2, 0));
    let after = std::fs::read(&path).unwrap();
    assert_eq!(before, after, "clean file must not be rewritten");
    let _ = std::fs::remove_file(&path);
}

#[test]
fn sweep_on_missing_or_corrupt_file_is_a_noop() {
    let path = temp_path("q6a-sweep-missing");
    let _ = std::fs::remove_file(&path);
    assert_eq!(sweep_memory_file_at(&path), (0, 0));
    assert!(!path.exists(), "sweep must not create the file");
    std::fs::write(&path, "{not json").unwrap();
    assert_eq!(sweep_memory_file_at(&path), (0, 0));
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "{not json",
        "corrupt file must be left alone"
    );
    let _ = std::fs::remove_file(&path);
}
