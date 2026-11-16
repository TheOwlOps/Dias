//! The Primary Bot's role map (Primary Bot design §3.4): the
//! LEARNED layer over the roster's static `description` layer.
//!
//! The static layer (each bot's owner-written `description`) says
//! what a teammate is FOR. This overlay says what the primary has
//! LEARNED about delegating to them: how many DMs it sent, how those
//! ended, and one short durable note per teammate ("slow on big
//! refactors", "great at log triage"). It is the Boom analogue of
//! the Grok Bot PM pattern — the point of contact studies the team
//! and routes smarter over time — built on Boom's rails: the overlay
//! is the PRIMARY'S OWN data, keyed by the primary's bot id, stored
//! in its own file, and never shared with or inherited by another
//! primary (per-bot isolation).
//!
//! Two writers, one module, one lock (design §10.1-Q13):
//!
//! - **The route-layer tally** ([`tally_dms_at`]): at the end of
//!   each of the primary's owner 1:1 turns, the routes hand this
//!   module every DM row the primary sent (global + the groups it
//!   sits in). Counting is by **DM-id watermark**: a row seen for
//!   the first time bumps `sent`; a seen row that has reached a
//!   terminal status bumps exactly one outcome counter, once.
//!   Watermark ids are pruned after [`WATERMARK_WINDOW_SECS`], and
//!   rows older than the window are invisible to the tally — a DM
//!   resolves within its 180 s leash (or the boot reconcile), so
//!   nothing real is lost, and a primary dormant for a month does
//!   not recount history on its next turn. Counters are all-time
//!   (Q14: no decay this round). DMs a subagent child sent count
//!   too — the child sends *as* the primary (it inherits the DM
//!   context), and the caps already treat them that way (Q11).
//! - **The `primary_note` tool's server executor**
//!   ([`PrimaryNoteExecutor`], implemented in the server routes):
//!   the tool is a stateless shell reading [`PRIMARY_NOTE_CONTEXT`]
//!   from the task-local, exactly like `dm_bot`. The executor checks
//!   the caller is the CURRENT designated primary, resolves the
//!   teammate by name, runs the secret shield, refuses notes over
//!   [`MAX_NOTE_CHARS`] (never truncates), and only then writes
//!   through this module.
//!
//! Storage: one JSON file at `$BOOM_HOME/primary_map.json`,
//! `{ "<primary_id>": { "teammates": { "<teammate_id>": {...} },
//! "seen_dm_ids": [...], "tallied_dm_ids": [...] } }`, saved by
//! tmp-file + rename under a single static write lock, so the tally
//! and a note write can never interleave a load→modify→save.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use super::dm::{BotDM, DmStatus};
use crate::server::state::boom_home_dir;

/// Hard cap on one role-map note, in characters (design §3.4/Q12:
/// longer is REFUSED by the executor, never silently truncated —
/// the lessons validate-and-refuse discipline).
pub const MAX_NOTE_CHARS: usize = 200;

/// Watermark retention + tally visibility window (design §10.1-Q10:
/// the two id lists are pruned on a 30-day window). A DM's whole
/// lifecycle (180 s recipient leash, boot reconcile) is far inside
/// this window, so pruning can never un-count a live exchange.
pub const WATERMARK_WINDOW_SECS: i64 = 30 * 24 * 3600;

/// The primary's tallied delegation record for one teammate.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct TeammateStats {
    /// DM rows from the primary to this teammate seen by the tally.
    #[serde(default)]
    pub sent: u64,
    /// Of those, how many ended `replied`.
    #[serde(default)]
    pub replied: u64,
    /// Of those, how many ended `timeout`.
    #[serde(default)]
    pub timeout: u64,
    /// Of those, how many ended `failed`.
    #[serde(default)]
    pub failed: u64,
    /// Status of the most recent tallied outcome (`""` until one
    /// lands). `BotDM` carries no resolution timestamp, so "most
    /// recent" is by the row's `created_at` — never invented.
    #[serde(default)]
    pub last_status: String,
    /// `created_at` of the DM row behind [`Self::last_status`].
    #[serde(default)]
    pub last_at: i64,
    /// The primary's own durable note about this teammate
    /// (≤ [`MAX_NOTE_CHARS`] chars, written via `primary_note`).
    #[serde(default)]
    pub note: String,
}

/// One watermark entry: a DM id the tally has already accounted
/// for, stamped with when the tally first saw it so the lists can
/// be pruned by age (the design's plain id lists, plus the stamp
/// the 30-day pruning rule needs to be implementable at all).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DmWatermark {
    pub id: String,
    pub at: i64,
}

/// Everything one primary has learned, keyed inside the file by
/// the primary's bot id.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrimaryOverlay {
    #[serde(default)]
    pub teammates: HashMap<String, TeammateStats>,
    #[serde(default)]
    pub seen_dm_ids: Vec<DmWatermark>,
    #[serde(default)]
    pub tallied_dm_ids: Vec<DmWatermark>,
}

/// The whole file: primary bot id → its overlay. A bot that is not
/// (or is no longer) primary simply has an entry nobody reads; a
/// NEW primary starts from its own empty entry — overlays are never
/// inherited or shared (design §3.4, per-bot isolation).
type PrimaryMapFile = HashMap<String, PrimaryOverlay>;

// ---------------------------------------------------------------------------
// Storage plumbing (path-parameterised, like lessons' *_at helpers)
// ---------------------------------------------------------------------------

pub fn primary_map_path() -> PathBuf {
    boom_home_dir().join("primary_map.json")
}

fn load_map_at(path: &Path) -> PrimaryMapFile {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_map_at(path: &Path, map: &PrimaryMapFile) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("role-map store: cannot create {}: {e}", parent.display()))?;
    }
    let body = serde_json::to_string_pretty(map)
        .map_err(|e| format!("role-map encode: {e}"))?;
    // tmp-file + rename (Q13): a crash mid-write leaves the previous
    // file intact, never a torn one.
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "primary_map.json".to_string());
    let tmp = path.with_file_name(format!("{file_name}.tmp"));
    std::fs::write(&tmp, body)
        .map_err(|e| format!("role-map store: cannot write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path)
        .map_err(|e| format!("role-map store: cannot replace {}: {e}", path.display()))?;
    Ok(())
}

/// Serializes every load→modify→save cycle on the role-map store
/// (Q13): the route tally and the `primary_note` executor both take
/// this guard for their whole read-modify-write, so two writers can
/// never load the same snapshot and drop each other's update.
static MAP_WRITE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn map_write_lock() -> std::sync::MutexGuard<'static, ()> {
    MAP_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

// ---------------------------------------------------------------------------
// Reads
// ---------------------------------------------------------------------------

/// The overlay one primary has accumulated (empty for a bot that
/// has never been primary, or whose entry does not exist).
pub fn overlay_at(path: &Path, primary_id: &str) -> PrimaryOverlay {
    load_map_at(path)
        .remove(primary_id)
        .unwrap_or_default()
}

pub fn overlay(primary_id: &str) -> PrimaryOverlay {
    overlay_at(&primary_map_path(), primary_id)
}

/// The roster-line suffix rendering one teammate's overlay entry
/// (design §3.4: the record rides the teammate's roster line in the
/// primary's block). `None` when there is nothing learned yet — no
/// sends and no note — so a fresh primary's roster stays byte-clean.
pub fn overlay_line_suffix(stats: &TeammateStats) -> Option<String> {
    let note = stats.note.trim();
    if stats.sent == 0 && note.is_empty() {
        return None;
    }
    let mut out = format!(
        " [delegation record: sent {} — {} replied, {} timed out, {} failed",
        stats.sent, stats.replied, stats.timeout, stats.failed
    );
    if !stats.last_status.is_empty() {
        out.push_str(&format!("; last outcome: {}", stats.last_status));
    }
    if !note.is_empty() {
        out.push_str(&format!("; your note: {note}"));
    }
    out.push(']');
    Some(out)
}

// ---------------------------------------------------------------------------
// Tally (route layer, design §10.1-Q10/Q11/Q14)
// ---------------------------------------------------------------------------

/// What one tally pass folded in (for tests and logs).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct TallyReport {
    pub newly_seen: usize,
    pub newly_tallied: usize,
}

/// Fold `dms` (every DM row the routes could find for this sender:
/// global rows + the rows of the groups it belongs to) into
/// `primary_id`'s overlay by DM-id watermark. Idempotent: running
/// it twice over the same rows changes nothing the second time.
/// Only rows with `from_bot_id == primary_id` count — the routes
/// pass whole lists, and a row the primary RECEIVED is not its
/// delegation record. Rows older than the watermark window are
/// skipped entirely (see the module doc).
pub fn tally_dms_at(
    path: &Path,
    primary_id: &str,
    dms: &[BotDM],
    now: i64,
) -> Result<TallyReport, String> {
    let _write_guard = map_write_lock();
    let mut map = load_map_at(path);
    let overlay = map.entry(primary_id.to_string()).or_default();

    // Prune watermarks that aged out of the window; rows that old
    // are invisible below, so a pruned id can never be recounted.
    let mut changed = false;
    let before = overlay.seen_dm_ids.len() + overlay.tallied_dm_ids.len();
    overlay
        .seen_dm_ids
        .retain(|w| now.saturating_sub(w.at) <= WATERMARK_WINDOW_SECS);
    overlay
        .tallied_dm_ids
        .retain(|w| now.saturating_sub(w.at) <= WATERMARK_WINDOW_SECS);
    if overlay.seen_dm_ids.len() + overlay.tallied_dm_ids.len() != before {
        changed = true;
    }

    let mut seen: HashSet<String> = overlay
        .seen_dm_ids
        .iter()
        .map(|w| w.id.clone())
        .collect();
    let mut tallied: HashSet<String> = overlay
        .tallied_dm_ids
        .iter()
        .map(|w| w.id.clone())
        .collect();

    let mut report = TallyReport::default();
    for dm in dms {
        if dm.from_bot_id != primary_id {
            continue;
        }
        if now.saturating_sub(dm.created_at) > WATERMARK_WINDOW_SECS {
            continue;
        }
        let stats = overlay
            .teammates
            .entry(dm.to_bot_id.clone())
            .or_default();
        if seen.insert(dm.id.clone()) {
            stats.sent += 1;
            overlay.seen_dm_ids.push(DmWatermark {
                id: dm.id.clone(),
                at: now,
            });
            report.newly_seen += 1;
            changed = true;
        }
        if dm.status != DmStatus::Pending && tallied.insert(dm.id.clone()) {
            match dm.status {
                DmStatus::Replied => stats.replied += 1,
                DmStatus::Timeout => stats.timeout += 1,
                DmStatus::Failed => stats.failed += 1,
                DmStatus::Pending => {}
            }
            // `last_*` follows the NEWEST tallied row (lists arrive
            // oldest-first per list, but the global list and the
            // group lists are merged by the caller, so guard on the
            // row's own timestamp instead of trusting order).
            if dm.created_at >= stats.last_at {
                stats.last_status = dm.status.as_str().to_string();
                stats.last_at = dm.created_at;
            }
            overlay.tallied_dm_ids.push(DmWatermark {
                id: dm.id.clone(),
                at: now,
            });
            report.newly_tallied += 1;
            changed = true;
        }
    }

    if changed {
        save_map_at(path, &map)?;
    }
    Ok(report)
}

pub fn tally_dms(primary_id: &str, dms: &[BotDM], now: i64) -> Result<TallyReport, String> {
    tally_dms_at(&primary_map_path(), primary_id, dms, now)
}

// ---------------------------------------------------------------------------
// Notes (written by the executor, design §10.1-Q12)
// ---------------------------------------------------------------------------

/// Store `note` as the primary's note on `teammate_id`, replacing
/// any previous note. Validation (caller is the primary, name
/// resolution, shield, length) is the executor's job — this is the
/// locked write it ends in (Q13).
pub fn set_note_at(
    path: &Path,
    primary_id: &str,
    teammate_id: &str,
    note: &str,
) -> Result<(), String> {
    let _write_guard = map_write_lock();
    let mut map = load_map_at(path);
    map.entry(primary_id.to_string())
        .or_default()
        .teammates
        .entry(teammate_id.to_string())
        .or_default()
        .note = note.to_string();
    save_map_at(path, &map)
}

pub fn set_note(primary_id: &str, teammate_id: &str, note: &str) -> Result<(), String> {
    set_note_at(&primary_map_path(), primary_id, teammate_id, note)
}

// ---------------------------------------------------------------------------
// primary_note executor context (the dm_bot / bot_factory pattern)
// ---------------------------------------------------------------------------

/// Runs one role-map note write. Implemented in the server routes
/// (`StoragePrimaryNote` in `routes::bots`), where the bot store is
/// available: the implementation verifies the caller is the CURRENT
/// designated primary, resolves the teammate's name against the
/// roster, passes the note through the secret shield and the
/// [`MAX_NOTE_CHARS`] cap, and writes through this module. `Err` is
/// a plain-language refusal the calling bot can act on.
#[async_trait]
pub trait PrimaryNoteExecutor: Send + Sync {
    async fn record_note(
        &self,
        caller_bot_id: &str,
        teammate_name: &str,
        note: &str,
    ) -> Result<String, String>;
}

/// Per-turn context for `primary_note`, carried in a tokio
/// task-local so the stateless tool can reach the executor and know
/// WHO is calling. Set by the turn routes around every bot turn
/// (1:1, group, channel — the same surfaces the bot-factory context
/// covers) and re-scoped for subagent children by the harness,
/// exactly like [`super::dm::DmContext`]: a child acts as its
/// parent bot, so its caller id IS the parent's.
#[derive(Clone)]
pub struct PrimaryNoteContext {
    /// The bot whose turn this is (the would-be note author).
    pub caller_bot_id: String,
    pub executor: Arc<dyn PrimaryNoteExecutor>,
}

tokio::task_local! {
    /// Set around every bot turn by the routes. Absent outside a
    /// bot turn — the tool then refuses to run.
    pub static PRIMARY_NOTE_CONTEXT: PrimaryNoteContext;
}

#[cfg(test)]
#[path = "primary_map_tests.rs"]
mod tests;
