//! Proof-bar tests for the closed learning loop (tools/lessons.rs).
//! Each test runs against an isolated temp store file — no global
//! home, no cross-test state.

use std::path::PathBuf;

use super::*;
use crate::security::secret_shield::SecretShield;

fn temp_path(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "dias-lessons-test-{}-{}",
        std::process::id(),
        tag
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("bot_lessons.json")
}

fn empty_shield() -> SecretShield {
    SecretShield::empty()
}

fn correction(text: &str, tags: &[&str]) -> NewLesson {
    NewLesson {
        text: text.to_string(),
        kind: LessonKind::OwnerCorrection,
        source: "session:test".to_string(),
        tags: tags.iter().map(|s| s.to_string()).collect(),
    }
}

fn draft(text: &str, tags: &[&str]) -> NewLesson {
    NewLesson {
        text: text.to_string(),
        kind: LessonKind::FailureFix,
        source: "digest:test".to_string(),
        tags: tags.iter().map(|s| s.to_string()).collect(),
    }
}

const INVOICE_LESSON: &str =
    "For invoice PDF tasks, extract the line items into a CSV file before summarizing the totals";

#[test]
fn correction_is_injected_in_relevant_turn_not_irrelevant() {
    let path = temp_path("relevant");
    add_lesson_at(&path, "botA", &correction(INVOICE_LESSON, &["invoice", "pdf", "csv"]), &empty_shield())
        .unwrap();

    // Relevant later turn (fresh "session": retrieval is by query,
    // not by session state) — the lesson reaches the prompt block.
    let block = lessons_prompt_block_at(&path, "botA", "please process this invoice pdf and summarize it")
        .expect("relevant query must inject the lesson");
    assert!(block.contains("extract the line items"), "block: {block}");

    // Usage was recorded by the injection.
    let stored = list_lessons_at(&path, "botA");
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].use_count, 1);
    assert!(stored[0].last_used_at > 0);

    // Irrelevant turn — nothing injected.
    let none = lessons_prompt_block_at(&path, "botA", "what is the weather in hanoi today");
    assert!(none.is_none(), "irrelevant query injected: {none:?}");
}

#[test]
fn lesson_never_crosses_bots() {
    let path = temp_path("isolation");
    add_lesson_at(&path, "botA", &correction(INVOICE_LESSON, &["invoice", "pdf"]), &empty_shield())
        .unwrap();
    // Same query, different bot: no injection, no visibility at all.
    assert!(lessons_prompt_block_at(&path, "botB", "process this invoice pdf please").is_none());
    assert!(list_lessons_at(&path, "botB").is_empty());
    // Deleting bot A's lesson id THROUGH bot B must not remove it.
    let id = list_lessons_at(&path, "botA")[0].id.clone();
    assert!(!delete_lesson_at(&path, "botB", &id).unwrap());
    assert_eq!(list_lessons_at(&path, "botA").len(), 1);
}

#[test]
fn secret_bearing_lesson_is_refused_and_never_stored() {
    // A shield built from a home whose .api_token is a known value.
    let home = std::env::temp_dir().join(format!("dias-lessons-shield-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).unwrap();
    let secret = "tok_live_1234567890abcdef1234567890";
    std::fs::write(home.join(".api_token"), format!("{secret}\n")).unwrap();
    let shield = SecretShield::build_from_home(&home);
    assert!(!shield.is_empty(), "fixture shield must track the token");

    let path = temp_path("secret");
    let err = add_lesson_at(
        &path,
        "botA",
        &correction(&format!("Always send the report using token {secret} in the header"), &["report"]),
        &shield,
    )
    .unwrap_err();
    assert!(matches!(err, ToolError::Blocked(_)), "got: {err}");
    assert!(list_lessons_at(&path, "botA").is_empty(), "refused lesson must not persist");
}

#[test]
fn near_duplicate_merges_and_bumps_confidence() {
    let path = temp_path("merge");
    let first = add_lesson_at(
        &path,
        "botA",
        &draft("When web_scrape fails on this site, retry with the browser tool instead", &["scrape"]),
        &empty_shield(),
    )
    .unwrap();
    assert!(!first.merged);
    assert_eq!(first.lesson.status, LessonStatus::Draft);
    assert!((first.lesson.confidence - 0.5).abs() < 1e-9);

    // Near-identical rewording (one token changed) merges.
    let second = add_lesson_at(
        &path,
        "botA",
        &draft("When web_scrape fails on this site, retry with the browser tool instead please", &["browser"]),
        &empty_shield(),
    )
    .unwrap();
    assert!(second.merged, "near-duplicate must merge, got a new lesson");
    assert_eq!(second.lesson.id, first.lesson.id);
    assert!((second.lesson.confidence - 0.6).abs() < 1e-9, "confidence: {}", second.lesson.confidence);
    assert!(second.lesson.tags.contains(&"browser".to_string()), "tags union: {:?}", second.lesson.tags);
    assert_eq!(list_lessons_at(&path, "botA").len(), 1);
}

#[test]
fn draft_is_not_injected_until_approved_rejection_removes_it() {
    let path = temp_path("draftgate");
    let out = add_lesson_at(&path, "botA", &draft(INVOICE_LESSON, &["invoice", "pdf"]), &empty_shield()).unwrap();
    assert_eq!(out.lesson.status, LessonStatus::Draft);
    // Drafts never reach a prompt, however relevant the query.
    assert!(lessons_prompt_block_at(&path, "botA", "process this invoice pdf").is_none());

    // Rejection deletes the draft outright.
    let path2 = temp_path("draftreject");
    let out2 = add_lesson_at(&path2, "botA", &draft(INVOICE_LESSON, &["invoice"]), &empty_shield()).unwrap();
    assert!(delete_lesson_at(&path2, "botA", &out2.lesson.id).unwrap());
    assert!(list_lessons_at(&path2, "botA").is_empty());

    // Approval makes it injectable and raises confidence.
    let approved = approve_lesson_at(&path, "botA", &out.lesson.id).unwrap().expect("draft exists");
    assert_eq!(approved.status, LessonStatus::Active);
    assert!(approved.confidence >= 0.8);
    let block = lessons_prompt_block_at(&path, "botA", "process this invoice pdf")
        .expect("approved lesson must inject");
    assert!(block.contains("line items"));
}

#[test]
fn archived_lessons_are_not_injected() {
    let path = temp_path("archive");
    let now = 1_800_000_000i64;
    add_lesson_at_now(&path, "botA", &correction(INVOICE_LESSON, &["invoice", "pdf"]), &empty_shield(), now)
        .unwrap();
    // Ninety-one days later with no use: archival sweeps it.
    let n = archive_stale_at(&path, "botA", now + ARCHIVE_AFTER_SECS + 1).unwrap();
    assert_eq!(n, 1);
    let stored = list_lessons_at(&path, "botA");
    assert_eq!(stored[0].status, LessonStatus::Archived);
    assert!(lessons_prompt_block_at(&path, "botA", "process this invoice pdf").is_none());
    // Archived is not deleted: the owner can still see it.
    assert_eq!(stored.len(), 1);
}

#[test]
fn injection_respects_block_budget() {
    let path = temp_path("budget");
    // Six long, mutually-relevant lessons; the block must stay
    // within INJECT_BLOCK_CHARS and carry at most INJECT_MAX_LESSONS.
    let texts = [
        "For invoice pdf work, extract every line item into the csv export and verify the totals against the invoice pdf header before summarizing; keep the currency column exactly as printed on the invoice itself",
        "When an invoice pdf total looks suspicious, compare the csv extract row by row against the scanned invoice pdf pages, especially discounts, shipping fees and tax lines near the bottom of the document",
        "Invoice pdf batches arriving by email should be saved into the invoices folder first, then extracted to csv with the invoice pdf filename as the csv name so the audit trail stays obvious later",
        "Never summarize an invoice pdf from memory or from the email subject; open the invoice pdf, build the csv extract, and only then describe totals, dates and the seller details you actually saw inside",
        "For credit notes that reference an invoice pdf, extract the negative line items into a separate csv section and mark them clearly, because mixing them into the invoice pdf totals corrupts the monthly sum",
        "An invoice pdf written in another language still goes through the same pipeline: extract to csv first, translate the csv headers afterwards, and keep the original invoice pdf wording in a notes column",
    ];
    for text in texts {
        add_lesson_at(&path, "botA", &correction(text, &["invoice", "pdf", "csv"]), &empty_shield()).unwrap();
    }
    assert_eq!(list_lessons_at(&path, "botA").len(), 6, "fixture lessons must not merge");
    let block = lessons_prompt_block_at(&path, "botA", "invoice pdf csv extract line items totals")
        .expect("relevant lessons inject");
    assert!(
        block.chars().count() <= INJECT_BLOCK_CHARS,
        "block is {} chars, cap {INJECT_BLOCK_CHARS}",
        block.chars().count()
    );
    let lines = block.lines().filter(|l| l.starts_with("- [")).count();
    assert!(lines <= INJECT_MAX_LESSONS, "injected {lines} lessons");
    assert!(lines >= 1);
}

#[test]
fn learning_switch_off_suppresses_injection_but_keeps_lessons() {
    let path = temp_path("switch");
    add_lesson_at(&path, "botA", &correction(INVOICE_LESSON, &["invoice"]), &empty_shield()).unwrap();
    set_learning_enabled_at(&path, "botA", false).unwrap();
    assert!(!learning_enabled_at(&path, "botA"));
    assert!(lessons_prompt_block_at(&path, "botA", "invoice pdf").is_none());
    assert!(lessons_section_at(&path, "botA", "invoice pdf").is_none());
    // Data is kept; turning it back on revives injection.
    assert_eq!(list_lessons_at(&path, "botA").len(), 1);
    set_learning_enabled_at(&path, "botA", true).unwrap();
    assert!(lessons_prompt_block_at(&path, "botA", "invoice pdf").is_some());
}

#[test]
fn failure_then_success_same_tool_drafts_a_lesson() {
    let steps: Vec<(String, Option<String>)> = vec![
        ("web_scrape".into(), Some("{\"error\": \"HTTP 403 from upstream\"}".into())),
        ("file_read".into(), Some("Error: file not found".into())),
        ("web_scrape".into(), Some("{\"ok\": true, \"markdown\": \"...\"}".into())),
        // file_read never recovers -> no draft for it.
    ];
    let drafts = failure_fix_drafts("sess-1", &steps);
    assert_eq!(drafts.len(), 1);
    assert_eq!(drafts[0].kind, LessonKind::FailureFix);
    assert!(drafts[0].text.contains("web_scrape"), "text: {}", drafts[0].text);
    assert!(drafts[0].text.contains("HTTP 403"), "text: {}", drafts[0].text);
    assert_eq!(drafts[0].source, "turn-digest:sess-1");

    // A drafted lesson lands as DRAFT (not injectable) via add.
    let path = temp_path("failfix");
    let out = add_lesson_at(&path, "botA", &drafts[0], &empty_shield()).unwrap();
    assert_eq!(out.lesson.status, LessonStatus::Draft);
}

#[test]
fn gate_lessons_are_mechanical_and_typed() {
    for gate in ["research", "transcript", "goal_evidence"] {
        let l = gate_lesson(gate, "sess-9").expect("known gate drafts");
        assert_eq!(l.kind, LessonKind::GateLesson);
        assert_eq!(l.source, format!("gate:{gate}:sess-9"));
        assert!(!l.tags.is_empty());
    }
    assert!(gate_lesson("unknown-gate", "s").is_none());
}

#[test]
fn cluster_detection_needs_three_active_lessons_sharing_a_tag() {
    let path = temp_path("cluster");
    for text in [
        "For spreadsheet exports, write xlsx with the documents tool",
        "For spreadsheet imports, read xlsx with the documents tool first",
    ] {
        add_lesson_at(&path, "botA", &correction(text, &["spreadsheet"]), &empty_shield()).unwrap();
    }
    let lessons = list_lessons_at(&path, "botA");
    assert!(strongest_lesson_cluster(&lessons, 3).is_none(), "two is not a cluster");
    add_lesson_at(
        &path,
        "botA",
        &correction("For spreadsheet totals, verify sums against the source rows", &["spreadsheet"]),
        &empty_shield(),
    )
    .unwrap();
    let lessons = list_lessons_at(&path, "botA");
    let (tag, cluster) = strongest_lesson_cluster(&lessons, 3).expect("three form a cluster");
    assert_eq!(tag, "spreadsheet");
    assert_eq!(cluster.len(), 3);
}

#[test]
fn concurrent_writes_never_lose_lessons() {
    // Regression (live find 2026-11-14): tool calls in one model step
    // run concurrently (parallel_tools defaults on). A teach turn
    // issued 3 record_lesson calls in one step and only 2 lessons
    // landed — each writer loaded the same snapshot and the last
    // save dropped the others. Parallel writers on one store file
    // must ALL land.
    let path = temp_path("concurrent");
    const THREADS: usize = 8;
    const PER_THREAD: usize = 5;
    std::thread::scope(|scope| {
        for t in 0..THREADS {
            let path = &path;
            scope.spawn(move || {
                for i in 0..PER_THREAD {
                    // Texts must be token-DISSIMILAR (unique vocabulary
                    // per write): near-identical rules would merge by
                    // design (MERGE_JACCARD) and shrink the count
                    // without any race.
                    add_lesson_at(
                        path,
                        "botA",
                        &correction(
                            &format!(
                                "Always word{t}alpha the word{t}bravo when word{i}charlie requires word{t}delta before word{i}echo during word{t}x{i}foxtrot work"
                            ),
                            &["concurrent"],
                        ),
                        &empty_shield(),
                    )
                    .unwrap();
                }
            });
        }
    });
    let lessons = list_lessons_at(&path, "botA");
    assert_eq!(
        lessons.len(),
        THREADS * PER_THREAD,
        "every concurrent write must persist"
    );
}
