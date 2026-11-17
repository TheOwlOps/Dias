//! Durable pending questions for owner-waiting parks.
//!
//! Boom has three owner-waiting parks — a parked PAYMENT approval
//! (the broker), a human-check help wait (CAPTCHA), and the
//! opt-in plan-approval gate — plus the
//! owner questions a tool can raise mid-call. Each park mechanism
//! owns its live waiter, but the QUESTION the owner is being asked
//! had no durable life of its own: it lived only inside the
//! waiting future, so nothing answered "what is this bot waiting
//! on?" across ticks, and a re-raise could stack a second prompt
//! on top of the first.
//!
//! This module is the thin durable layer ON TOP of those
//! mechanisms (it replaces none of them): one record per parked
//! work item, persisted to `$BOOM_HOME/park-questions.json`, with
//! a strict lifecycle:
//!
//! - **Raise** — the first raise of a question for a work item
//!   creates its record.
//! - **Re-raise of the SAME question** (same kind, bot, session,
//!   tool and text) reuses the record: same id, original
//!   `created_at`, no duplicate prompt for the owner.
//! - **A DIFFERENT question for the same work item** replaces the
//!   record and withdraws the old one — the owner never faces two
//!   live questions for the same parked work.
//! - **Resolution, answer, timeout, or the work completing**
//!   clears the record (callers clear on every park resolution
//!   path; an expired record is pruned on read, which is how a
//!   timeout clears a question nobody is left waiting on).
//! - **Persistence** — records are plain data on disk, so an
//!   unanswered question survives a restart as-is; only its live
//!   waiter is gone (the park mechanisms resolve those to their
//!   own fail-closed outcomes, exactly as before).
//!
//! The slot key is `(kind, bot_id, session_id, tool)`: one live
//! question per kind of wait, per bot turn, per tool. Records
//! carry NO tool arguments — only the human-facing summary /
//! reason text the owner already sees on the park surface.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use super::state::{atomic_write_secret, boom_home_dir, now_epoch};

/// Park kinds that raise an owner question. Stable strings: they
/// are persisted and ride the approvals snapshot.
pub const KIND_PAYMENT: &str = "payment";
pub const KIND_CHALLENGE: &str = "challenge";
pub const KIND_QUESTION: &str = "question";
pub const KIND_PLAN: &str = "plan";

/// One durable pending question.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ParkQuestion {
    pub id: String,
    /// One of the `KIND_*` constants.
    pub kind: String,
    pub bot_id: String,
    pub session_id: String,
    pub tool: String,
    /// The human-facing question text (approval summary, help
    /// reason, or question prompt) — display text only.
    pub text: String,
    pub created_at: i64,
    pub expires_at: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct ParkQuestionStore {
    #[serde(default)]
    records: Vec<ParkQuestion>,
    #[serde(default)]
    seq: u64,
}

/// What one [`raise_at`] call did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RaiseOutcome {
    /// A new record was created.
    Created,
    /// The same question was already standing: the existing
    /// record was reused untouched (no duplicate).
    Reused,
    /// A different question stood in the slot: it was withdrawn
    /// (removed) and the new record replaced it.
    Replaced { withdrawn_id: String },
}

fn store_path_at(home: &Path) -> PathBuf {
    home.join("park-questions.json")
}

fn load_store_at(home: &Path) -> ParkQuestionStore {
    std::fs::read_to_string(store_path_at(home))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_store_at(home: &Path, store: &ParkQuestionStore) -> Result<(), String> {
    let body = serde_json::to_string_pretty(store)
        .map_err(|e| format!("park questions encode: {e}"))?;
    atomic_write_secret(home, "park-questions.json", &body)
        .map(|_| ())
        .map_err(|e| format!("park questions write: {e}"))
}

/// Serializes every load→mutate→save cycle on the store (the
/// goal-runner store pattern): concurrent parks on different bots
/// must never load the same snapshot and drop each other's record.
static STORE_WRITE_LOCK: Mutex<()> = Mutex::new(());

fn mutate_store_at<T>(home: &Path, f: impl FnOnce(&mut ParkQuestionStore) -> (bool, T)) -> T {
    let _guard = STORE_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut store = load_store_at(home);
    // Expired questions are cleared by their timeout wherever the
    // store is touched, not only on read paths.
    let now = now_epoch();
    let before = store.records.len();
    store.records.retain(|r| r.expires_at > now);
    let pruned = store.records.len() != before;
    let (dirty, out) = f(&mut store);
    if dirty || pruned {
        if let Err(e) = save_store_at(home, &store) {
            eprintln!("[boom-core] park questions save failed: {e}");
        }
    }
    out
}

fn same_slot(r: &ParkQuestion, kind: &str, bot_id: &str, session_id: &str, tool: &str) -> bool {
    r.kind == kind && r.bot_id == bot_id && r.session_id == session_id && r.tool == tool
}

/// Raise (or re-raise) the pending question for one parked work
/// item, against the store at `home`. `ttl_secs` bounds the
/// record's life; a REUSED record keeps its original expiry (a
/// re-raise must not quietly extend the owner's wait).
pub fn raise_at(
    home: &Path,
    kind: &str,
    bot_id: &str,
    session_id: &str,
    tool: &str,
    text: &str,
    ttl_secs: i64,
) -> (ParkQuestion, RaiseOutcome) {
    let now = now_epoch();
    mutate_store_at(home, |store| {
        if let Some(existing) = store
            .records
            .iter()
            .find(|r| same_slot(r, kind, bot_id, session_id, tool) && r.text == text)
        {
            return (false, (existing.clone(), RaiseOutcome::Reused));
        }
        let withdrawn = store
            .records
            .iter()
            .find(|r| same_slot(r, kind, bot_id, session_id, tool))
            .map(|r| r.id.clone());
        if let Some(old_id) = &withdrawn {
            store.records.retain(|r| &r.id != old_id);
        }
        store.seq += 1;
        let record = ParkQuestion {
            id: format!("pq_{now}_{}", store.seq),
            kind: kind.to_string(),
            bot_id: bot_id.to_string(),
            session_id: session_id.to_string(),
            tool: tool.to_string(),
            text: text.to_string(),
            created_at: now,
            expires_at: now + ttl_secs.max(1),
        };
        store.records.push(record.clone());
        let outcome = match withdrawn {
            Some(withdrawn_id) => RaiseOutcome::Replaced { withdrawn_id },
            None => RaiseOutcome::Created,
        };
        (true, (record, outcome))
    })
}

/// Clear the pending question in one slot (resolution, answer,
/// timeout, or the parked work completing). Returns true when a
/// record was removed.
pub fn clear_at(home: &Path, kind: &str, bot_id: &str, session_id: &str, tool: &str) -> bool {
    mutate_store_at(home, |store| {
        let before = store.records.len();
        store
            .records
            .retain(|r| !same_slot(r, kind, bot_id, session_id, tool));
        (store.records.len() != before, store.records.len() != before)
    })
}

/// Clear one record by id, whatever slot it sits in (the broker
/// knows its park by request id). Returns true when removed.
pub fn clear_by_id_at(home: &Path, id: &str) -> bool {
    mutate_store_at(home, |store| {
        let before = store.records.len();
        store.records.retain(|r| r.id != id);
        (store.records.len() != before, store.records.len() != before)
    })
}

/// Live records from the store at `home` (expired pruned).
pub fn list_at(home: &Path) -> Vec<ParkQuestion> {
    mutate_store_at(home, |store| (false, store.records.clone()))
}

/// The record standing in one slot, if any.
pub fn standing_at(
    home: &Path,
    kind: &str,
    bot_id: &str,
    session_id: &str,
    tool: &str,
) -> Option<ParkQuestion> {
    list_at(home)
        .into_iter()
        .find(|r| same_slot(r, kind, bot_id, session_id, tool))
}

// ---------------------------------------------------------------------------
// Production wrappers (the process-global $BOOM_HOME store)
// ---------------------------------------------------------------------------

pub fn raise(
    kind: &str,
    bot_id: &str,
    session_id: &str,
    tool: &str,
    text: &str,
    ttl_secs: i64,
) -> (ParkQuestion, RaiseOutcome) {
    raise_at(&boom_home_dir(), kind, bot_id, session_id, tool, text, ttl_secs)
}

pub fn clear(kind: &str, bot_id: &str, session_id: &str, tool: &str) -> bool {
    clear_at(&boom_home_dir(), kind, bot_id, session_id, tool)
}

pub fn clear_by_id(id: &str) -> bool {
    clear_by_id_at(&boom_home_dir(), id)
}

pub fn list() -> Vec<ParkQuestion> {
    list_at(&boom_home_dir())
}

/// Snapshot shape for the approvals surface (additive key —
/// surfaces that predate it ignore it).
pub fn snapshot() -> Vec<serde_json::Value> {
    list()
        .iter()
        .map(|r| {
            serde_json::json!({
                "id": r.id,
                "kind": r.kind,
                "bot_id": r.bot_id,
                "session_id": r.session_id,
                "tool": r.tool,
                "text": r.text,
                "created_at": r.created_at,
                "expires_at": r.expires_at,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_home(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "boom-park-questions-test-{}-{}",
            std::process::id(),
            tag
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn same_question_reraise_reuses_the_record() {
        let home = temp_home("reuse");
        let (first, outcome) = raise_at(
            &home,
            KIND_PAYMENT,
            "bot_a",
            "sess_1",
            "stripe_create_charge",
            "Charge a card — Pro plan (49 USD)",
            900,
        );
        assert_eq!(outcome, RaiseOutcome::Created);
        // The same question raised again (a retry, a second tick):
        // the SAME record comes back — same id, same created_at —
        // and the store still holds exactly one question.
        let (again, outcome) = raise_at(
            &home,
            KIND_PAYMENT,
            "bot_a",
            "sess_1",
            "stripe_create_charge",
            "Charge a card — Pro plan (49 USD)",
            900,
        );
        assert_eq!(outcome, RaiseOutcome::Reused);
        assert_eq!(again.id, first.id);
        assert_eq!(again.created_at, first.created_at);
        assert_eq!(list_at(&home).len(), 1);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn different_question_replaces_and_withdraws_the_old_one() {
        let home = temp_home("replace");
        let (first, _) = raise_at(
            &home,
            KIND_CHALLENGE,
            "bot_a",
            "sess_1",
            "web_fetch",
            "A human check (CAPTCHA / challenge) on a.example is blocking this bot",
            900,
        );
        let (second, outcome) = raise_at(
            &home,
            KIND_CHALLENGE,
            "bot_a",
            "sess_1",
            "web_fetch",
            "A human check (CAPTCHA / challenge) on b.example is blocking this bot",
            900,
        );
        assert_eq!(
            outcome,
            RaiseOutcome::Replaced {
                withdrawn_id: first.id.clone()
            }
        );
        assert_ne!(second.id, first.id);
        // The owner never sees two live questions for the same
        // parked work: only the replacement stands.
        let live = list_at(&home);
        assert_eq!(live.len(), 1);
        assert_eq!(live[0].id, second.id);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn different_slots_coexist_and_clear_is_scoped() {
        let home = temp_home("slots");
        raise_at(&home, KIND_PAYMENT, "bot_a", "sess_1", "tool_a", "pay?", 900);
        raise_at(&home, KIND_CHALLENGE, "bot_a", "sess_1", "web_fetch", "check?", 900);
        raise_at(&home, KIND_PAYMENT, "bot_b", "sess_9", "tool_a", "pay?", 900);
        assert_eq!(list_at(&home).len(), 3);
        // Resolution clears exactly its own slot.
        assert!(clear_at(&home, KIND_PAYMENT, "bot_a", "sess_1", "tool_a"));
        assert!(!clear_at(&home, KIND_PAYMENT, "bot_a", "sess_1", "tool_a"));
        let live = list_at(&home);
        assert_eq!(live.len(), 2);
        assert!(live.iter().all(|r| !(r.bot_id == "bot_a" && r.kind == KIND_PAYMENT)));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn records_persist_across_a_simulated_restart() {
        let home = temp_home("restart");
        let (record, _) = raise_at(
            &home,
            KIND_PAYMENT,
            "bot_a",
            "sess_1",
            "stripe_create_charge",
            "Charge a card — Pro plan (49 USD)",
            900,
        );
        // A restart is, for this store, a fresh load from disk:
        // the unanswered question is still there, as-is.
        let live = list_at(&home);
        assert_eq!(live.len(), 1);
        assert_eq!(live[0], record);
        assert!(standing_at(
            &home,
            KIND_PAYMENT,
            "bot_a",
            "sess_1",
            "stripe_create_charge"
        )
        .is_some());
        // The on-disk file is the persistence: it exists and names
        // the question.
        let raw = std::fs::read_to_string(home.join("park-questions.json")).unwrap();
        assert!(raw.contains("Charge a card"), "raw store: {raw}");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn expired_questions_are_cleared_by_their_timeout() {
        let home = temp_home("expiry");
        // A record whose expiry is already in the past (written
        // directly, as a long-parked question would look after its
        // budget elapsed).
        let store = ParkQuestionStore {
            records: vec![ParkQuestion {
                id: "pq_old_1".to_string(),
                kind: KIND_PAYMENT.to_string(),
                bot_id: "bot_a".to_string(),
                session_id: "sess_1".to_string(),
                tool: "tool_a".to_string(),
                text: "pay?".to_string(),
                created_at: 10,
                expires_at: 20,
            }],
            seq: 1,
        };
        save_store_at(&home, &store).unwrap();
        assert!(list_at(&home).is_empty(), "expired record is pruned on read");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn clear_by_id_removes_exactly_that_record() {
        let home = temp_home("byid");
        let (a, _) = raise_at(&home, KIND_PAYMENT, "bot_a", "s1", "tool_a", "pay a?", 900);
        let (b, _) = raise_at(&home, KIND_PAYMENT, "bot_a", "s1", "tool_b", "pay b?", 900);
        assert!(clear_by_id_at(&home, &a.id));
        let live = list_at(&home);
        assert_eq!(live.len(), 1);
        assert_eq!(live[0].id, b.id);
        let _ = std::fs::remove_dir_all(&home);
    }
}
