//! Role-map store tests: watermark
//! counting semantics (exactly-once for in-turn and late outcomes),
//! window pruning, per-primary isolation of the file, note writes,
//! and the roster-line rendering. Path-parameterised throughout —
//! no test touches the real `$BOOM_HOME`.

use super::*;
use crate::groups::dm::{BotDM, DmStatus};
use std::path::PathBuf;

fn temp_path(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "boom-primary-map-test-{}-{}",
        std::process::id(),
        tag
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("primary_map.json")
}

fn dm(id: &str, from: &str, to: &str, status: DmStatus, created_at: i64) -> BotDM {
    BotDM {
        id: id.to_string(),
        group_id: None,
        from_bot_id: from.to_string(),
        from_bot_name: from.to_string(),
        to_bot_id: to.to_string(),
        to_bot_name: to.to_string(),
        task: "do the thing properly".to_string(),
        context: String::new(),
        reply: None,
        status,
        depth: 1,
        reply_to_msg_id: None,
        created_at,
        ack_text: None,
        ack_at: None,
        block_class: None,
        block_origin: None,
    }
}

const NOW: i64 = 1_700_000_000;

#[test]
fn tally_counts_a_terminal_dm_exactly_once() {
    // The in-turn case: the DM was sent AND resolved inside the
    // turn that just ended — the end-of-turn tally sees the final
    // row directly, and a later re-tally (next turn) must not
    // recount either the send or the outcome.
    let path = temp_path("once");
    let rows = vec![dm("d1", "p", "b", DmStatus::Replied, NOW - 60)];
    let report = tally_dms_at(&path, "p", &rows, NOW).unwrap();
    assert_eq!(report, TallyReport { newly_seen: 1, newly_tallied: 1 });
    let report = tally_dms_at(&path, "p", &rows, NOW + 10).unwrap();
    assert_eq!(report, TallyReport::default());
    let overlay = overlay_at(&path, "p");
    let stats = &overlay.teammates["b"];
    assert_eq!(stats.sent, 1);
    assert_eq!(stats.replied, 1);
    assert_eq!(stats.timeout, 0);
    assert_eq!(stats.failed, 0);
    assert_eq!(stats.last_status, "replied");
    assert_eq!(stats.last_at, NOW - 60);
}

#[test]
fn tally_counts_a_late_outcome_when_it_lands() {
    // The after-turn case: the DM is still pending at the end of
    // the sending turn (async), so only the send counts; when a
    // later turn's tally sees the terminal row, the outcome counts
    // — once.
    let path = temp_path("late");
    let pending = vec![dm("d1", "p", "b", DmStatus::Pending, NOW - 60)];
    let report = tally_dms_at(&path, "p", &pending, NOW).unwrap();
    assert_eq!(report, TallyReport { newly_seen: 1, newly_tallied: 0 });
    let stats = &overlay_at(&path, "p").teammates["b"];
    assert_eq!(stats.sent, 1);
    assert_eq!(stats.timeout, 0);
    assert_eq!(stats.last_status, "");

    let done = vec![dm("d1", "p", "b", DmStatus::Timeout, NOW - 60)];
    let report = tally_dms_at(&path, "p", &done, NOW + 3600).unwrap();
    assert_eq!(report, TallyReport { newly_seen: 0, newly_tallied: 1 });
    let report = tally_dms_at(&path, "p", &done, NOW + 7200).unwrap();
    assert_eq!(report, TallyReport::default());
    let stats = &overlay_at(&path, "p").teammates["b"];
    assert_eq!(stats.sent, 1, "the send must not recount");
    assert_eq!(stats.timeout, 1);
    assert_eq!(stats.last_status, "timeout");
    assert_eq!(stats.last_at, NOW - 60);
}

#[test]
fn tally_ignores_other_senders_and_ancient_rows() {
    let path = temp_path("scope");
    let rows = vec![
        // A DM the primary RECEIVED: not its delegation record.
        dm("d1", "b", "p", DmStatus::Replied, NOW - 60),
        // A DM another bot sent inside a shared group list.
        dm("d2", "b", "c", DmStatus::Failed, NOW - 60),
        // The primary's own DM, but older than the window: history,
        // not a live record (its watermarks would be pruned anyway).
        dm(
            "d3",
            "p",
            "b",
            DmStatus::Replied,
            NOW - WATERMARK_WINDOW_SECS - 1,
        ),
    ];
    let report = tally_dms_at(&path, "p", &rows, NOW).unwrap();
    assert_eq!(report, TallyReport::default());
    assert!(overlay_at(&path, "p").teammates.is_empty());
}

#[test]
fn tally_prunes_watermarks_outside_the_window() {
    let path = temp_path("prune");
    let rows = vec![dm("d1", "p", "b", DmStatus::Replied, NOW)];
    tally_dms_at(&path, "p", &rows, NOW).unwrap();
    assert_eq!(overlay_at(&path, "p").seen_dm_ids.len(), 1);

    // A tally a month later (no rows in view) prunes both lists;
    // the all-time counters stay — pruning forgets WHICH rows were
    // counted, never the counts (Q14).
    let later = NOW + WATERMARK_WINDOW_SECS + 1;
    tally_dms_at(&path, "p", &[], later).unwrap();
    let overlay = overlay_at(&path, "p");
    assert!(overlay.seen_dm_ids.is_empty());
    assert!(overlay.tallied_dm_ids.is_empty());
    assert_eq!(overlay.teammates["b"].sent, 1);
    assert_eq!(overlay.teammates["b"].replied, 1);
}

#[test]
fn notes_are_keyed_to_their_own_primary() {
    let path = temp_path("notes");
    set_note_at(&path, "p1", "b", "slow on big refactors").unwrap();
    set_note_at(&path, "p2", "b", "great at log triage").unwrap();
    assert_eq!(overlay_at(&path, "p1").teammates["b"].note, "slow on big refactors");
    assert_eq!(overlay_at(&path, "p2").teammates["b"].note, "great at log triage");
    // Replacement, not accumulation.
    set_note_at(&path, "p1", "b", "improved after the parser rewrite").unwrap();
    assert_eq!(
        overlay_at(&path, "p1").teammates["b"].note,
        "improved after the parser rewrite"
    );
    // A note creates the stats entry without inventing counts.
    assert_eq!(overlay_at(&path, "p1").teammates["b"].sent, 0);
    // The tmp file never lingers after a rename-save.
    assert!(path.exists());
    assert!(!path.with_file_name("primary_map.json.tmp").exists());
}

#[test]
fn overlay_suffix_renders_record_and_note() {
    assert_eq!(overlay_line_suffix(&TeammateStats::default()), None);
    let stats = TeammateStats {
        sent: 6,
        replied: 5,
        timeout: 1,
        failed: 0,
        last_status: "timeout".to_string(),
        last_at: NOW,
        note: "batch questions — it answers once, well".to_string(),
    };
    let suffix = overlay_line_suffix(&stats).unwrap();
    assert!(suffix.contains("sent 6"), "{suffix}");
    assert!(suffix.contains("5 replied"), "{suffix}");
    assert!(suffix.contains("1 timed out"), "{suffix}");
    assert!(suffix.contains("last outcome: timeout"), "{suffix}");
    assert!(suffix.contains("batch questions"), "{suffix}");
    // A note alone (no sends yet) still renders.
    let note_only = TeammateStats {
        note: "prefers terse tasks".to_string(),
        ..Default::default()
    };
    assert!(overlay_line_suffix(&note_only)
        .unwrap()
        .contains("prefers terse tasks"));
}
