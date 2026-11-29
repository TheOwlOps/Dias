//! Per-session turn evidence digests.
//!
//! After every agent (ReAct) turn, the wiring layer computes a
//! [`TurnDigest`] from the turn's recorded trajectory — tools used,
//! files/URLs touched, errors seen, subagents spawned, plan progress
//! — and appends it to the session's digest ring at
//! `$BOOM_HOME/turn_digests/<session_id>.json` (a JSON array, newest
//! last, capped at [`MAX_DIGESTS_PER_SESSION`]). `GET
//! /api/sessions/{id}/last-turn` reads the newest one back.
//!
//! Recording is best-effort, like [`super::usage`]: a failed write
//! never fails the turn. Chitchat fast-path turns run no tools and
//! record no digest — there is no trajectory to digest.

use std::path::{Path, PathBuf};

use crate::harness::trajectory::TurnDigest;

use super::state::boom_home_dir;

const DIGESTS_DIR: &str = "turn_digests";
/// Bounded retention: at most this many digests are kept per session.
pub const MAX_DIGESTS_PER_SESSION: usize = 20;

fn digests_dir() -> PathBuf {
    boom_home_dir().join(DIGESTS_DIR)
}

/// Map a session id to a filesystem-safe file stem — the same mapping
/// `Trajectory::export_json` applies, so a session's trajectory
/// exports and digest files sanitize identically.
fn digest_file_in(dir: &Path, session_id: &str) -> PathBuf {
    let safe_id: String = session_id
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    dir.join(format!("{safe_id}.json"))
}

/// All digests recorded for a session, oldest first.
fn load_turn_digests_at(dir: &Path, session_id: &str) -> Vec<TurnDigest> {
    std::fs::read_to_string(digest_file_in(dir, session_id))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

/// The most recent digest recorded for a session, if any.
///
/// Parallel-chat semantics (design §2.2): when digests carry a
/// TurnPool `seq`, "last" is the digest of the highest-`seq` turn
/// that has COMMITTED — parallel turns finish out of order, so the
/// ring's write order no longer identifies the latest turn. When no
/// digest carries a `seq` (pre-pool rings), the ring's last entry
/// wins, exactly as before.
fn last_turn_digest_at(dir: &Path, session_id: &str) -> Option<TurnDigest> {
    let all = load_turn_digests_at(dir, session_id);
    let mut best: Option<(u64, usize, TurnDigest)> = None;
    for (idx, d) in all.iter().enumerate() {
        if let Some(seq) = d.seq {
            let wins = best
                .as_ref()
                .map(|(bs, bi, _)| seq > *bs || (seq == *bs && idx > *bi))
                .unwrap_or(true);
            if wins {
                best = Some((seq, idx, d.clone()));
            }
        }
    }
    match best {
        Some((_, _, d)) => Some(d),
        None => all.into_iter().last(),
    }
}

/// Serializes the load→push→write cycle in
/// [`record_turn_digest_at`] (the `STORE_WRITE_LOCK` pattern from
/// `tools::memory`): parallel turns of one session finish at
/// arbitrary times, and two unguarded writers each loading the same
/// ring snapshot would silently drop one another's digest.
static DIGEST_WRITE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn digest_write_lock() -> std::sync::MutexGuard<'static, ()> {
    DIGEST_WRITE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// Append one digest to the session's ring, dropping the oldest
/// entries beyond [`MAX_DIGESTS_PER_SESSION`]. Best-effort.
fn record_turn_digest_at(dir: &Path, digest: &TurnDigest) {
    let _guard = digest_write_lock();
    let mut all = load_turn_digests_at(dir, &digest.session_id);
    all.push(digest.clone());
    if all.len() > MAX_DIGESTS_PER_SESSION {
        all.drain(..all.len() - MAX_DIGESTS_PER_SESSION);
    }
    let body = match serde_json::to_string_pretty(&all) {
        Ok(b) => b,
        Err(_) => return,
    };
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    let _ = std::fs::write(digest_file_in(dir, &digest.session_id), body);
}

/// Record one completed turn's digest under `$BOOM_HOME`.
pub fn record_turn_digest(digest: &TurnDigest) {
    record_turn_digest_at(&digests_dir(), digest);
}

/// The most recent turn digest for a session, from `$BOOM_HOME`.
pub fn last_turn_digest(session_id: &str) -> Option<TurnDigest> {
    last_turn_digest_at(&digests_dir(), session_id)
}

/// All digests recorded for a session, oldest first — the evidence
/// base for teach-by-demonstration (`tools::teach`).
pub fn turn_digests(session_id: &str) -> Vec<TurnDigest> {
    load_turn_digests_at(&digests_dir(), session_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::trajectory::{PlanDigest, ToolUseCount};

    fn digest(session_id: &str, ts: i64) -> TurnDigest {
        TurnDigest {
            session_id: session_id.to_string(),
            ts,
            success: true,
            stop_reason: "ok".to_string(),
            steps: 1,
            tools_used: vec![ToolUseCount {
                name: "file_read".into(),
                count: 1,
            }],
            files_touched: vec!["/tmp/a.txt".into()],
            urls_fetched: vec![],
            errors: vec![],
            subagents: 0,
            browser_actions: vec![],
            plan: None,
            ticket_id: None,
            turn_id: None,
            seq: None,
        }
    }

    #[test]
    fn record_and_read_back_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        assert!(last_turn_digest_at(dir.path(), "s1").is_none());

        record_turn_digest_at(dir.path(), &digest("s1", 100));
        record_turn_digest_at(dir.path(), &digest("s1", 200));

        let last = last_turn_digest_at(dir.path(), "s1").expect("digest recorded");
        assert_eq!(last.ts, 200);
        assert_eq!(last.session_id, "s1");
        assert_eq!(last.files_touched, vec!["/tmp/a.txt"]);
        // Sessions are isolated from each other.
        assert!(last_turn_digest_at(dir.path(), "s2").is_none());
    }

    #[test]
    fn retention_is_bounded_per_session() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..(MAX_DIGESTS_PER_SESSION + 5) {
            record_turn_digest_at(dir.path(), &digest("busy", i as i64));
        }
        let all = load_turn_digests_at(dir.path(), "busy");
        assert_eq!(all.len(), MAX_DIGESTS_PER_SESSION);
        // The oldest were dropped; the newest survived.
        assert_eq!(all.first().unwrap().ts, 5);
        assert_eq!(
            all.last().unwrap().ts,
            (MAX_DIGESTS_PER_SESSION + 4) as i64
        );
    }

    #[test]
    fn digest_with_plan_survives_the_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let mut d = digest("planned", 42);
        d.plan = Some(PlanDigest { done: 3, total: 5 });
        record_turn_digest_at(dir.path(), &d);
        let back = last_turn_digest_at(dir.path(), "planned").expect("recorded");
        assert_eq!(back, d);
    }

    #[test]
    fn digest_ticket_id_roundtrips_and_absent_stays_absent() {
        let dir = tempfile::tempdir().unwrap();
        let mut d = digest("ticketed", 7);
        d.ticket_id = Some("tkt_0123456789abcdef".to_string());
        record_turn_digest_at(dir.path(), &d);
        let back = last_turn_digest_at(dir.path(), "ticketed").expect("recorded");
        assert_eq!(back.ticket_id.as_deref(), Some("tkt_0123456789abcdef"));
        // A non-ticket digest serializes without the field at all
        // (pre-ticket shape preserved byte-for-byte at the JSON level).
        let plain = digest("plain", 8);
        let text = serde_json::to_string(&plain).unwrap();
        assert!(!text.contains("ticket_id"), "plain digest: {text}");
    }

    #[test]
    fn last_turn_prefers_highest_seq_not_write_order() {
        // Parallel turns commit out of order: seq 2's digest lands
        // BEFORE seq 1's. `last-turn` must still answer seq 2's —
        // it is the latest turn that committed (design §2.2).
        let dir = tempfile::tempdir().unwrap();
        let mut d2 = digest("par", 200);
        d2.turn_id = Some("turn-2".to_string());
        d2.seq = Some(2);
        let mut d1 = digest("par", 100);
        d1.turn_id = Some("turn-1".to_string());
        d1.seq = Some(1);
        record_turn_digest_at(dir.path(), &d2);
        record_turn_digest_at(dir.path(), &d1);
        let last = last_turn_digest_at(dir.path(), "par").expect("digest recorded");
        assert_eq!(last.turn_id.as_deref(), Some("turn-2"));
        assert_eq!(last.seq, Some(2));
        // Both digests survived in the ring (no lost update).
        assert_eq!(load_turn_digests_at(dir.path(), "par").len(), 2);
    }

    #[test]
    fn concurrent_records_lose_no_digest() {
        // The store-write lock: N threads recording at once must
        // ALL land in the ring (up to retention), none overwritten
        // by a stale snapshot.
        let dir = tempfile::tempdir().unwrap();
        let dir_path = dir.path().to_path_buf();
        let handles: Vec<_> = (0..8)
            .map(|i| {
                let d = dir_path.clone();
                std::thread::spawn(move || {
                    record_turn_digest_at(&d, &digest("conc", i));
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        assert_eq!(load_turn_digests_at(dir.path(), "conc").len(), 8);
    }

    #[test]
    fn corrupt_digest_file_reads_as_empty() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("broken.json"), "not json").unwrap();
        assert!(last_turn_digest_at(dir.path(), "broken").is_none());
    }
}
