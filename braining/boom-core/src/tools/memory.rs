//! Per-bot long-term memory — the bot remembers the user
//! across sessions.
//!
//! Facts live at `$BOOM_HOME/bot_memory.json`:
//! `{ "<bot_id>": [ {id, text, created_at}, ... ] }`. Bots save facts
//! with `remember_fact`, read them with `recall_facts`, drop stale
//! ones with `forget_fact`; the newest facts are also injected into
//! the bot's system context at the start of every turn (see
//! `resolve_bot_context`), so memory actually shapes replies instead
//! of sitting in a drawer. Users can inspect/clear a bot's memory via
//! `GET|DELETE /api/bots/{id}/memory...`.
//!
//! Bot identity comes from the per-turn `BOT_FACTORY_CONTEXT` (set by
//! the turn routes around every bot turn) — outside a bot turn the
//! tools refuse to run rather than guessing whose memory it is.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::groups::bot_factory::BOT_FACTORY_CONTEXT;
use crate::security::pattern_scrub::scrub_text;
use crate::server::state::boom_home_dir;
use super::{opt_str, req_str, schema_of, Tool, ToolError};

pub const MAX_FACTS_PER_BOT: usize = 100;
const MAX_FACT_CHARS: usize = 500;
const PROMPT_FACTS: usize = 30;
const PROMPT_BLOCK_CHARS: usize = 2_400;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryFact {
    pub id: String,
    pub text: String,
    pub created_at: i64,
}

type MemoryFile = HashMap<String, Vec<MemoryFact>>;

fn memory_path() -> PathBuf {
    boom_home_dir().join("bot_memory.json")
}

fn load_all_at(path: &Path) -> MemoryFile {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_all_at(path: &Path, data: &MemoryFile) -> Result<(), ToolError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let body = serde_json::to_string_pretty(data)
        .map_err(|e| ToolError::Other(format!("memory encode: {e}")))?;
    std::fs::write(path, body)?;
    Ok(())
}

/// Serializes every load→mutate→save cycle on the memory store.
/// Tool calls in one model step run CONCURRENTLY (parallel_tools
/// defaults on), turns serialize only per conversation, and
/// subagent children write under the parent bot's identity — so
/// parallel writers on the ONE shared `bot_memory.json` each load
/// the same snapshot and the last save silently drops the others'
/// facts (store-race audit V1; the lessons store lost records to
/// exactly this, fixed `db239481`). The guard lives in the two
/// innermost mutators (`add_fact_at` / `remove_fact_at`) only:
/// `add_extracted_facts_at` re-enters `add_fact_at` per candidate
/// and must not wrap the batch, or a plain Mutex would deadlock.
static STORE_WRITE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn store_write_lock() -> std::sync::MutexGuard<'static, ()> {
    STORE_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

static FACT_COUNTER: AtomicU64 = AtomicU64::new(0);

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub(crate) fn facts_at(path: &Path, bot_id: &str) -> Vec<MemoryFact> {
    load_all_at(path).remove(bot_id).unwrap_or_default()
}

pub(crate) fn add_fact_at(path: &Path, bot_id: &str, text: &str) -> Result<MemoryFact, ToolError> {
    let _guard = store_write_lock();
    // Q6-A: scrub card material BEFORE the length check, dedupe and
    // save, so the limits and the dedupe key are computed on the
    // scrubbed text and no card number ever reaches the file. The
    // scrub is silent about values (kinds only, dropped here).
    let (scrubbed, _) = scrub_text(text.trim());
    let text = scrubbed.as_str();
    if text.is_empty() {
        return Err(ToolError::InvalidArgs("fact text is empty".to_string()));
    }
    if text.chars().count() > MAX_FACT_CHARS {
        return Err(ToolError::InvalidArgs(format!(
            "fact is too long (max {MAX_FACT_CHARS} chars) — summarize it"
        )));
    }
    let mut all = load_all_at(path);
    let facts = all.entry(bot_id.to_string()).or_default();
    if let Some(existing) = facts.iter().find(|f| f.text == text) {
        return Ok(existing.clone());
    }
    if facts.len() >= MAX_FACTS_PER_BOT {
        return Err(ToolError::Other(format!(
            "memory is full ({MAX_FACTS_PER_BOT} facts) — forget stale facts with forget_fact first"
        )));
    }
    let n = FACT_COUNTER.fetch_add(1, Ordering::Relaxed);
    let fact = MemoryFact {
        id: format!("mem_{}_{}_{}", now_secs(), std::process::id(), n),
        text: text.to_string(),
        created_at: now_secs(),
    };
    facts.push(fact.clone());
    save_all_at(path, &all)?;
    Ok(fact)
}

/// Comparison key for duplicate detection: diacritic-folded,
/// lowercased, whitespace-collapsed text — so "Người dùng thích cà
/// phê" and "nguoi dung thich  ca phe" key identically.
fn fact_dedupe_key(text: &str) -> String {
    fold_text(text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Jaccard similarity of two token sets (0.0 when either is empty —
/// tokenless facts fall back to the exact-key check alone).
pub(crate) fn token_jaccard(a: &HashSet<String>, b: &HashSet<String>) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let inter = a.intersection(b).count() as f64;
    let union = a.union(b).count() as f64;
    inter / union
}

/// Token overlap (Jaccard, over the recall tokenizer) at or above
/// which an extracted candidate counts as a near-duplicate of a fact
/// already stored — or of one kept earlier from the same batch. At
/// 0.75, rewording one word in a seven-token fact still dedupes,
/// while a shorter fact that merely shares a topic (or adds a real
/// detail) survives.
pub(crate) const EXTRACTED_FACT_NEAR_DUP_JACCARD: f64 = 0.75;

/// Store up to `max` NEW facts for `bot_id` from `candidates`,
/// skipping: blanks, facts over [`MAX_FACT_CHARS`], exact duplicates
/// (under [`fact_dedupe_key`]) of stored facts, and near-duplicates
/// ([`EXTRACTED_FACT_NEAR_DUP_JACCARD`]) of stored facts or of
/// candidates kept earlier in the same batch. Returns how many facts
/// were actually written. This is the write path for AUTOMATED fact
/// producers (the post-compact extractor) that cannot ask the user
/// which of two phrasings to keep — dedupe is deliberately
/// conservative rather than clever: a skipped candidate costs one
/// fact, a stored duplicate pollutes every future turn's prompt.
pub(crate) fn add_extracted_facts_at(
    path: &Path,
    bot_id: &str,
    candidates: &[String],
    max: usize,
) -> usize {
    if max == 0 || candidates.is_empty() {
        return 0;
    }
    let mut seen: Vec<(String, HashSet<String>)> = facts_at(path, bot_id)
        .iter()
        .map(|f| {
            (
                fact_dedupe_key(&f.text),
                tokenize(&f.text).into_iter().collect(),
            )
        })
        .collect();
    let mut stored = 0;
    for cand in candidates {
        if stored >= max {
            break;
        }
        let text = cand.trim();
        if text.is_empty() || text.chars().count() > MAX_FACT_CHARS {
            continue;
        }
        let key = fact_dedupe_key(text);
        if key.is_empty() {
            continue;
        }
        let tokens: HashSet<String> = tokenize(text).into_iter().collect();
        let dup = seen.iter().any(|(k, t)| {
            *k == key || token_jaccard(&tokens, t) >= EXTRACTED_FACT_NEAR_DUP_JACCARD
        });
        if dup {
            continue;
        }
        match add_fact_at(path, bot_id, text) {
            Ok(_) => {
                seen.push((key, tokens));
                stored += 1;
            }
            // Memory full or a write error: keep what landed, stop.
            Err(_) => break,
        }
    }
    stored
}

/// [`add_extracted_facts_at`] against the default memory store.
pub(crate) fn add_extracted_facts(bot_id: &str, candidates: &[String], max: usize) -> usize {
    add_extracted_facts_at(&memory_path(), bot_id, candidates, max)
}

/// Q6-A boot sweep: scrub card material out of facts already stored
/// in the memory file at `path` (written by older builds, or edited
/// by hand — the write path above cannot protect those). Returns
/// `(scanned, changed)`: total facts examined and facts whose text
/// changed. The file is rewritten ONLY when at least one fact
/// changed, so a clean file stays byte-identical; a rewrite keeps
/// every entry's id and timestamp and touches only the scrubbed
/// text. Best-effort and silent about values: a missing or corrupt
/// file means `(0, 0)`, never a failure — the sweep must not break
/// startup, and the read-path scrub below still protects the model.
/// Idempotent: a second sweep over the same file changes nothing.
pub(crate) fn sweep_memory_file_at(path: &Path) -> (usize, usize) {
    let _guard = store_write_lock();
    let mut all = load_all_at(path);
    let mut scanned = 0usize;
    let mut changed = 0usize;
    for facts in all.values_mut() {
        for fact in facts.iter_mut() {
            scanned += 1;
            let (scrubbed, _) = scrub_text(&fact.text);
            if scrubbed != fact.text {
                fact.text = scrubbed;
                changed += 1;
            }
        }
    }
    if changed > 0 {
        // A failed rewrite leaves the in-memory result unpersisted
        // but the sweep still reports what it found; the next boot
        // retries. The dirty facts stay on disk until a rewrite
        // succeeds — the read path scrubs them in the meantime.
        let _ = save_all_at(path, &all);
    }
    (scanned, changed)
}

pub(crate) fn remove_fact_at(path: &Path, bot_id: &str, fact_id: &str) -> Result<bool, ToolError> {
    let _guard = store_write_lock();
    let mut all = load_all_at(path);
    let Some(facts) = all.get_mut(bot_id) else {
        return Ok(false);
    };
    let before = facts.len();
    facts.retain(|f| f.id != fact_id);
    let removed = facts.len() != before;
    if removed {
        save_all_at(path, &all)?;
    }
    Ok(removed)
}

/// Compact local-time label for when a fact was saved, e.g.
/// "2026-10-22 14:03". Facts are stamped at second resolution (see
/// `now_secs`), but a minute-resolution label is the right grain for
/// the prompt: facts routinely share a day (near-identical facts
/// saved minutes apart are exactly the conflict case this block
/// must disambiguate), and the block's newest-first sort —
/// created_at descending, insertion order breaking same-second
/// ties — carries the remaining precision.
fn fact_date_label(created_at: i64) -> String {
    chrono::DateTime::from_timestamp(created_at, 0)
        .map(|utc| {
            utc.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_else(|| "????-??-?? ??:??".to_string())
}

/// The system-prompt block injected at turn start (None when the bot
/// has no facts yet). The header labels the block as recalled-from-
/// earlier-sessions (NOT actions performed this turn) and the block
/// carries two honesty rules: a bot answering from these facts must
/// say it is recalling, never narrate a remembered fact as something
/// it just did (the case-12 failure); and when facts conflict, the
/// newest one wins — facts render newest-first, each prefixed with
/// its save-time label, so the bot can actually tell which is
/// newest (the case-23 run-B failure: an outdated near-identical
/// fact recited over the freshest one).
pub(crate) fn memory_prompt_block_at(path: &Path, bot_id: &str) -> Option<String> {
    let facts = facts_at(path, bot_id);
    if facts.is_empty() {
        return None;
    }
    let mut block = String::from(
        "## Điều bạn nhớ từ các phiên trước (không phải việc bạn vừa làm trong lượt này)\n\
         Facts you saved about this user and your work together in earlier conversations, \
         newest first, each prefixed with when it was saved. Use them naturally; update \
         them with remember_fact / forget_fact when they change.\n\
         Khi trả lời dựa trên một điều trong trí nhớ này thay vì tự thực hiện trong lượt \
         này, hãy nói rõ là bạn đang nhớ lại (ví dụ \"theo em nhớ…\") — không bao giờ kể \
         một điều đã nhớ như thể đó là hành động bạn vừa thực hiện trong lượt này.\n\
         Khi hai điều trong trí nhớ này mâu thuẫn nhau, điều mới nhất (theo mốc thời \
         gian ở đầu mỗi dòng) là điều hiện hành — điều cũ hơn đã bị thay thế. Nếu không \
         chắc điều nào còn đúng, hãy nói rõ là bạn chưa chắc thay vì lặng lẽ chọn một cái:\n",
    );
    // Newest first by creation time — an explicit sort, not just
    // reversing the stored list, so the promise holds even if the
    // file was edited or facts merged out of order. Same-second
    // ties break toward the later append (the newer save).
    let mut order: Vec<usize> = (0..facts.len()).collect();
    order.sort_by(|&a, &b| {
        facts[b]
            .created_at
            .cmp(&facts[a].created_at)
            .then_with(|| b.cmp(&a))
    });
    for &i in order.iter().take(PROMPT_FACTS) {
        let fact = &facts[i];
        // Q6-A: defense in depth — a fact written by an older build
        // or edited by hand may still hold card material; the model
        // must never see it, even before the boot sweep rewrites it.
        let (text, _) = scrub_text(&fact.text);
        let line = format!("- [{}] {}\n", fact_date_label(fact.created_at), text);
        if block.chars().count() + line.chars().count() > PROMPT_BLOCK_CHARS {
            break;
        }
        block.push_str(&line);
    }
    Some(block.trim_end().to_string())
}

pub fn facts_for(bot_id: &str) -> Vec<MemoryFact> {
    facts_at(&memory_path(), bot_id)
}

pub fn remove_fact(bot_id: &str, fact_id: &str) -> Result<bool, ToolError> {
    remove_fact_at(&memory_path(), bot_id, fact_id)
}

/// Injected when a bot has no facts yet, so it knows the memory
/// tools exist and when to reach for them (without this, models
/// happily *promise* to remember and never call the tool).
pub const MEMORY_EMPTY_HINT: &str = "## Your long-term memory\nYou have memory tools \
    (remember_fact, recall_facts, forget_fact). When the user tells you durable facts \
    about themselves — name, preferences, projects, decisions, how they like things \
    done — save them with remember_fact so future conversations remember. Do not just \
    say you will remember: call the tool. One exception: when the user states their \
    own ADDRESS / where they are or live, save it with set_user_location instead — \
    the user's location is user-level and shared by every bot, not per-bot memory.";

pub fn memory_prompt_block(bot_id: &str) -> Option<String> {
    memory_prompt_block_at(&memory_path(), bot_id)
}

// ---------------------------------------------------------------------------
// User location — ONE user-level value, shared by every bot
//
// Per-bot memory (above) is the wrong scope for the user's own
// location: the owner talks to many bots, and every one of them must
// answer "tìm quán gần nhất" from the same anchor. The location is
// therefore stored in the kv store (`settings.user_location`, see
// `storage::USER_LOCATION_KEY`) — the same SQLite database the server
// itself uses — and injected into every turn by `resolve_bot_context`
// (see `user_location_prompt_block`). The `set_user_location` tool
// below is the in-turn write path; it deliberately does NOT require
// a bot identity (unlike the memory tools): the value is about the
// user, so there is no bot to scope it to. Reads/writes open the
// database file directly, the same pattern `session_search` and the
// cron tools use for cross-cutting state.
// ---------------------------------------------------------------------------

/// Max length of the stored location text (it rides in every turn's
/// prompt; a real address is far shorter).
pub const MAX_USER_LOCATION_CHARS: usize = 500;

fn boom_db_path() -> PathBuf {
    boom_home_dir().join("boom.db")
}

/// Read the stored user location from the database at `db_path`.
/// `None` when the file/key is absent or the value is blank.
pub(crate) fn read_user_location_at(db_path: &Path) -> Option<String> {
    if !db_path.exists() {
        return None;
    }
    let storage = crate::storage::Storage::open(db_path).ok()?;
    storage
        .kv()
        .get(crate::storage::USER_LOCATION_KEY)
        .ok()
        .flatten()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// Write (or, for `None`/blank, clear) the stored user location in
/// the database at `db_path`.
pub(crate) fn write_user_location_at(
    db_path: &Path,
    location: Option<&str>,
) -> Result<(), ToolError> {
    let storage = crate::storage::Storage::open(db_path)
        .map_err(|e| ToolError::Other(format!("user location store open failed: {e}")))?;
    match location.map(str::trim).filter(|v| !v.is_empty()) {
        Some(value) => storage
            .kv()
            .set(crate::storage::USER_LOCATION_KEY, value)
            .map_err(|e| ToolError::Other(format!("user location save failed: {e}"))),
        None => storage
            .kv()
            .delete(crate::storage::USER_LOCATION_KEY)
            .map(|_| ())
            .map_err(|e| ToolError::Other(format!("user location clear failed: {e}"))),
    }
}

/// The stored user location from the live database (`$BOOM_HOME/boom.db`).
pub fn read_user_location() -> Option<String> {
    read_user_location_at(&boom_db_path())
}

fn write_user_location(location: Option<&str>) -> Result<(), ToolError> {
    write_user_location_at(&boom_db_path(), location)
}

// ---------------------------------------------------------------------------
// Auto-detected user location (kv `settings.user_location_auto` +
// `settings.user_location_auto_enabled`) — where the user's machine
// detected itself (OS report via the desktop shell, the bot browser's
// geolocation, or a coarse IP lookup). Written by the
// `get_current_location` cascade below and by the
// `PUT /api/settings/user-location-auto` report route; read by the
// prompt block. Never replaces the user-stated location above.
// ---------------------------------------------------------------------------

/// Read the stored auto-detected location record from the database
/// at `db_path`. `None` when absent or corrupt.
pub(crate) fn read_user_location_auto_at(
    db_path: &Path,
) -> Option<crate::storage::UserLocationAuto> {
    if !db_path.exists() {
        return None;
    }
    let storage = crate::storage::Storage::open(db_path).ok()?;
    storage
        .kv()
        .get_json(crate::storage::USER_LOCATION_AUTO_KEY)
        .ok()
        .flatten()
}

/// Write (or, for `None`, clear) the auto-detected location record in
/// the database at `db_path`.
pub(crate) fn write_user_location_auto_at(
    db_path: &Path,
    record: Option<&crate::storage::UserLocationAuto>,
) -> Result<(), ToolError> {
    let storage = crate::storage::Storage::open(db_path)
        .map_err(|e| ToolError::Other(format!("auto location store open failed: {e}")))?;
    match record {
        Some(record) => storage
            .kv()
            .set_json(crate::storage::USER_LOCATION_AUTO_KEY, record)
            .map(|_| ())
            .map_err(|e| ToolError::Other(format!("auto location save failed: {e}"))),
        None => storage
            .kv()
            .delete(crate::storage::USER_LOCATION_AUTO_KEY)
            .map(|_| ())
            .map_err(|e| ToolError::Other(format!("auto location clear failed: {e}"))),
    }
}

/// Read the auto-detection on/off flag from the database at
/// `db_path`: ABSENT = enabled.
pub(crate) fn read_user_location_auto_enabled_at(db_path: &Path) -> bool {
    if !db_path.exists() {
        return true;
    }
    let Ok(storage) = crate::storage::Storage::open(db_path) else {
        return true;
    };
    storage
        .kv()
        .get(crate::storage::USER_LOCATION_AUTO_ENABLED_KEY)
        .ok()
        .flatten()
        .map(|v| v.trim() != "0")
        .unwrap_or(true)
}

/// Persist the auto-detection on/off flag in the database at `db_path`.
pub(crate) fn write_user_location_auto_enabled_at(
    db_path: &Path,
    enabled: bool,
) -> Result<(), ToolError> {
    let storage = crate::storage::Storage::open(db_path)
        .map_err(|e| ToolError::Other(format!("auto location store open failed: {e}")))?;
    storage
        .kv()
        .set(
            crate::storage::USER_LOCATION_AUTO_ENABLED_KEY,
            if enabled { "1" } else { "0" },
        )
        .map(|_| ())
        .map_err(|e| ToolError::Other(format!("auto location flag save failed: {e}")))
}

/// The stored auto-detected record from the live database.
pub fn read_user_location_auto() -> Option<crate::storage::UserLocationAuto> {
    read_user_location_auto_at(&boom_db_path())
}

fn write_user_location_auto(
    record: Option<&crate::storage::UserLocationAuto>,
) -> Result<(), ToolError> {
    write_user_location_auto_at(&boom_db_path(), record)
}

/// The auto-detection on/off flag from the live database (absent = on).
pub fn read_user_location_auto_enabled() -> bool {
    read_user_location_auto_enabled_at(&boom_db_path())
}

/// The system-prompt block carrying the user's location into EVERY
/// turn (assembled by `resolve_bot_context` next to the memory
/// block). Always returns a block: when a location is stored, the
/// block hands it to the bot silently; when none is stored, the
/// block is the one instruction that makes a "nearest …" request
/// ask once, save the answer, and proceed in the same turn —
/// instead of every bot in every fresh session starting blind.
pub fn user_location_prompt_block(location: Option<&str>) -> String {
    user_location_prompt_block_with_auto(location, None)
}

/// Human age phrase for a detection timestamp ("just now",
/// "5 minutes ago", "3 hours ago", "2 days ago").
fn detected_age_phrase(detected_at: i64, now: i64) -> String {
    let age = now.saturating_sub(detected_at).max(0);
    if age < 90 {
        "just now".to_string()
    } else if age < 3600 {
        format!("{} minutes ago", age / 60)
    } else if age < 86_400 {
        format!("{} hours ago", age / 3600)
    } else {
        format!("{} days ago", age / 86_400)
    }
}

/// The location prompt block with the auto-detected record taken
/// into account. Three cases, in precedence order:
///
/// 1. A user-STATED location exists → that block (unchanged): stated
///    always wins, auto is not even mentioned.
/// 2. No stated location but an auto-detected record exists → the
///    block presents it WITH its source, accuracy label and age: a
///    usable anchor, but coarse values are city-level only and must
///    never be presented as the user's exact address. Freshness
///    mirrors the `get_current_location` cascade exactly: a record
///    within [`AUTO_LOCATION_FRESH_SECS`] is presented plainly;
///    an older one is still shown (the tool likewise serves it as
///    a last resort) but flagged STALE in terms the model cannot
///    miss, with a refresh-before-relying instruction — it must
///    never read as a fresh fix.
/// 3. Neither → the bot does not know where the user is: it must
///    FIRST call `get_current_location` (which checks the automatic
///    sources on the user's own machine) and only ask the user when
///    that finds nothing. A location may reach the bot ONLY from the
///    user stating it or from `get_current_location`'s labeled
///    result — the bot never infers one itself.
pub fn user_location_prompt_block_with_auto(
    location: Option<&str>,
    auto: Option<&crate::storage::UserLocationAuto>,
) -> String {
    if let Some(loc) = location.map(str::trim).filter(|v| !v.is_empty()) {
        return format!(
            "## The user's location (user-level — shared by all bots)\n\
             The user has told Boom where they are: \"{loc}\"\n\
             Use this silently as the anchor for any nearest / near-me / gần nhất / \
             quanh đây request — do NOT ask for their location again, and follow the \
             local-search skill for such requests. If the user states a NEW own \
             location (where they now are/live), update it with set_user_location. \
             A place named only as a search anchor (\"gần chợ Bến Thành\") is NOT the \
             user's location: search from it for that request only, never save it."
        );
    }
    if let Some(auto) = auto.filter(|a| !a.display_label().is_empty()) {
        let label = auto.display_label();
        let now = now_secs();
        let age = detected_age_phrase(auto.detected_at, now);
        // Freshness, mirroring the cascade: age ≤ AUTO_LOCATION_FRESH_SECS
        // is fresh; beyond it the record is STALE (the tool serves such
        // a record only as a last resort and flags it `stale:true`).
        let stale_note = if now.saturating_sub(auto.detected_at) > AUTO_LOCATION_FRESH_SECS {
            "STALE: this detection is over 24 hours old — the user may \
             have moved since. Do NOT treat it as their current position: \
             for any location-anchored request, FIRST call \
             get_current_location to refresh it, and fall back to the \
             value above ONLY if that call finds nothing fresher.\n"
        } else {
            ""
        };
        return format!(
            "## The user's location — auto-detected (user-level — shared by all bots)\n\
             No user-stated location is saved, but this machine auto-detected one: \
             \"{label}\" (source: {source}, accuracy: {accuracy}, detected {age}).\n\
             {stale_note}\
             Use it as the anchor for nearest / near-me / gần nhất / quanh đây \
             requests and follow the local-search skill. Respect the accuracy \
             label: a coarse / city-level value is a CITY-level anchor only — \
             never present it as the user's exact street address, and say which \
             anchor you measured from. Call get_current_location to refresh it, \
             and if the user states their own location, save that with \
             set_user_location instead — a stated location always overrides \
             auto-detection.",
            source = auto.source,
            accuracy = auto.accuracy_label,
        );
    }
    "## The user's location — NOT set yet\n\
     You do NOT know where the user is, and no bot does: no user location is \
     saved and none has been auto-detected yet. For any nearest / near-me / \
     gần nhất / quanh đây request, FIRST call get_current_location — it checks \
     the automatic sources on the user's own machine (device/browser/IP) and \
     returns a labeled result. Only if it returns found:false, ask ONCE for \
     their address or area (street, ward/district, city). When the user \
     answers by stating where THEY are or live (\"anh ở …\"), FIRST save it \
     with set_user_location (user-level: every bot will know it), THEN search \
     from that anchor in the same turn. A place named only as a search anchor \
     (\"gần X\") is not their location — do not save it. A location may reach \
     you ONLY from the user stating it or from get_current_location's labeled \
     result — never guess or infer one yourself from language, timezone, or \
     anything else."
        .to_string()
}

fn current_bot_id() -> Result<String, ToolError> {
    BOT_FACTORY_CONTEXT
        .try_with(|ctx| ctx.requester_bot_id.clone())
        .map_err(|_| {
            ToolError::Other(
                "memory tools only work inside a bot conversation".to_string(),
            )
        })
}

fn fact_json(f: &MemoryFact) -> Value {
    // `created_label` is the same human-readable save-time label the
    // prompt block prefixes facts with, so recall_facts output lets
    // the model judge recency without decoding raw epoch seconds.
    // (Ordering here is untouched: ranked results stay score-first.)
    //
    // Q6-A: `fact_json` is the single funnel for every model-facing
    // fact rendering — the `remember_fact` reply and both
    // `recall_facts` branches below — so scrubbing here covers all
    // of them at once. The owner-facing `GET /api/bots/{id}/memory`
    // route builds its own JSON and is deliberately NOT scrubbed:
    // the owner inspecting their own memory is not a model egress.
    // A fact scrubbed here keeps its id/timestamp: only `text` is
    // replaced by the marker.
    let (text, _) = scrub_text(&f.text);
    serde_json::json!({
        "id": f.id,
        "text": text,
        "created_at": f.created_at,
        "created_label": fact_date_label(f.created_at),
    })
}

// ---------------------------------------------------------------------------
// Ranked recall
//
// `recall_facts` used to filter facts by a raw substring `contains()`
// of the whole query, so a multi-word query only matched a fact that
// contained the exact string. Ranking instead tokenizes query and
// facts, scores token overlap weighted by inverse document frequency
// (computed over this bot's own fact set — it is small, so an
// in-memory pass is fine), adds a bonus for an exact phrase hit, and
// returns matches best-first.
// ---------------------------------------------------------------------------

/// Fold one char for tokenization: Latin letters with diacritics
/// collapse to their base letter, so an undiacritized query ("ca
/// phe") matches diacritized fact text ("cà phê") and vice versa.
/// Vietnamese is covered in both its single-diacritic letters
/// (ă/â/ê/ô/ơ/ư/đ) and the precomposed two-mark vowels, which live in
/// the Latin Extended Additional block organized by vowel
/// (U+1EA0–1EB7 = a, 1EB8–1EC7 = e, 1EC8–1ECB = i, 1ECC–1EE3 = o,
/// 1EE4–1EF1 = u, 1EF2–1EF9 = y). Decomposed text needs no folding:
/// combining marks are non-alphanumeric, so the tokenizer splits
/// them off and the base letters still tokenize together.
fn fold_char(c: char) -> char {
    match c {
        'à'..='å' => 'a',
        'è'..='ë' => 'e',
        'ì'..='ï' => 'i',
        'ò'..='ö' => 'o',
        'ù'..='ü' => 'u',
        'ý' | 'ÿ' => 'y',
        // (â/ê/ô already fall inside the Latin-1 ranges above.)
        'ă' => 'a',
        'ơ' => 'o',
        'ư' => 'u',
        'đ' => 'd',
        'ç' => 'c',
        'ñ' => 'n',
        '\u{1ea0}'..='\u{1eb7}' => 'a',
        '\u{1eb8}'..='\u{1ec7}' => 'e',
        '\u{1ec8}'..='\u{1ecb}' => 'i',
        '\u{1ecc}'..='\u{1ee3}' => 'o',
        '\u{1ee4}'..='\u{1ef1}' => 'u',
        '\u{1ef2}'..='\u{1ef9}' => 'y',
        _ => c,
    }
}

pub(crate) fn fold_text(text: &str) -> String {
    text.to_lowercase().chars().map(fold_char).collect()
}

/// Search tokens for `text`: folded, split on non-alphanumerics,
/// tokens shorter than 2 chars dropped (initials, stray letters).
pub(crate) fn tokenize(text: &str) -> Vec<String> {
    fold_text(text)
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| t.chars().count() >= 2)
        .map(str::to_string)
        .collect()
}

/// Bonus added when a fact contains the whole (folded) query phrase.
const PHRASE_BONUS: f64 = 0.25;

/// A fact paired with its relevance score for one query.
pub(crate) struct ScoredFact {
    pub fact: MemoryFact,
    pub score: f64,
}

/// Rank `facts` against `query`: score is the IDF-weighted share of
/// distinct query tokens present in the fact (0..=1), plus
/// [`PHRASE_BONUS`] for an exact phrase hit. Only facts scoring > 0
/// are returned, ordered by score desc, then recency (created_at)
/// desc. An empty/tokenless query matches nothing.
pub(crate) fn rank_facts(facts: &[MemoryFact], query: &str) -> Vec<ScoredFact> {
    let query_tokens: Vec<String> = {
        let mut seen = HashSet::new();
        tokenize(query)
            .into_iter()
            .filter(|t| seen.insert(t.clone()))
            .collect()
    };
    if query_tokens.is_empty() || facts.is_empty() {
        return Vec::new();
    }
    let fact_tokens: Vec<HashSet<String>> = facts
        .iter()
        .map(|f| tokenize(&f.text).into_iter().collect())
        .collect();
    let n = facts.len() as f64;
    // Robertson IDF over this fact set: tokens appearing in many
    // facts ("user", "likes") weigh less than rare ones.
    let idf = |t: &str| -> f64 {
        let df = fact_tokens.iter().filter(|s| s.contains(t)).count() as f64;
        (1.0 + (n - df + 0.5) / (df + 0.5)).ln().max(0.0)
    };
    let total_weight: f64 = query_tokens.iter().map(|t| idf(t)).sum();
    if total_weight <= 0.0 {
        return Vec::new();
    }
    let folded_query = fold_text(query.trim());
    let mut scored: Vec<ScoredFact> = facts
        .iter()
        .zip(fact_tokens.iter())
        .filter_map(|(fact, tokens)| {
            let matched: f64 = query_tokens
                .iter()
                .filter(|t| tokens.contains(t.as_str()))
                .map(|t| idf(t))
                .sum();
            if matched <= 0.0 {
                return None;
            }
            let mut score = matched / total_weight;
            if !folded_query.is_empty() && fold_text(&fact.text).contains(&folded_query) {
                score += PHRASE_BONUS;
            }
            Some(ScoredFact {
                fact: fact.clone(),
                score,
            })
        })
        .collect();
    scored.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.fact.created_at.cmp(&a.fact.created_at))
    });
    scored
}

// ---------------------------------------------------------------------------
// Tools
// ---------------------------------------------------------------------------

pub struct RememberFact;

#[async_trait]
impl Tool for RememberFact {
    fn name(&self) -> &str {
        "remember_fact"
    }
    fn description(&self) -> &str {
        "Save one durable fact to YOUR long-term memory for this user (preferences, names, \
         projects, decisions, how they like things done). The fact is shown to you at the \
         start of every future conversation, across sessions. Save facts worth remembering \
         — not transcripts or one-off details. One fact per call, short and self-contained. \
         For the user's own address / where they are or live, use set_user_location \
         instead — that one is user-level and shared by all bots."
    }
    fn schema(&self) -> Value {
        schema_of(&[("text", "string", "The fact to remember")], &["text"])
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let bot_id = current_bot_id()?;
        let text = req_str(&args, "text")?;
        let fact = add_fact_at(&memory_path(), &bot_id, &text)?;
        Ok(serde_json::json!({
            "saved": true,
            "fact": fact_json(&fact),
            "total": facts_for(&bot_id).len(),
        }))
    }
}

pub struct RecallFacts;

#[async_trait]
impl Tool for RecallFacts {
    fn name(&self) -> &str {
        "recall_facts"
    }
    fn description(&self) -> &str {
        "List the facts in your long-term memory, optionally searched with a `query`: \
         matching facts come back ranked by relevance (token overlap, rarer words \
         weigh more, diacritics-insensitive), each with a `score`. Your newest facts \
         are also injected automatically at the start of every conversation — use this \
         when you need the full list or a specific detail."
    }
    fn schema(&self) -> Value {
        schema_of(&[("query", "string", "Optional search query (ranked match)")], &[])
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let bot_id = current_bot_id()?;
        let query = opt_str(&args, "query", "");
        let all = facts_for(&bot_id);
        let facts: Vec<Value> = if query.trim().is_empty() {
            all.iter().map(fact_json).collect()
        } else {
            rank_facts(&all, &query)
                .into_iter()
                .map(|s| {
                    let mut v = fact_json(&s.fact);
                    v["score"] = serde_json::json!((s.score * 10_000.0).round() / 10_000.0);
                    v
                })
                .collect()
        };
        Ok(serde_json::json!({ "count": facts.len(), "facts": facts }))
    }
}

pub struct ForgetFact;

#[async_trait]
impl Tool for ForgetFact {
    fn name(&self) -> &str {
        "forget_fact"
    }
    fn description(&self) -> &str {
        "Delete one fact from your long-term memory by its id (from recall_facts) — use \
         when a fact is wrong, outdated, or the user asks you to forget it."
    }
    fn schema(&self) -> Value {
        schema_of(&[("id", "string", "Fact id from recall_facts")], &["id"])
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let bot_id = current_bot_id()?;
        let id = req_str(&args, "id")?;
        let removed = remove_fact(&bot_id, &id)?;
        Ok(serde_json::json!({ "removed": removed }))
    }
}

pub struct SetUserLocation;

#[async_trait]
impl Tool for SetUserLocation {
    fn name(&self) -> &str {
        "set_user_location"
    }
    fn description(&self) -> &str {
        "Save the USER's own location/address (the address text as they stated it, e.g. \
         \"123 Nguyễn Huệ, Quận 1, TP.HCM\") at USER level: it is shared by ALL bots and \
         shown at the start of every future conversation, so nearest/near-me requests \
         have an anchor. Call this when the user states where THEY are or live — \
         including when they answer your question about their location. Do NOT call it \
         for a place named only as a search anchor (\"find X near Y\" / \"gần X\") — an \
         anchor is not where the user is, and saving it would corrupt their location. \
         Replaces any previously saved location. Other durable facts about the user \
         still go to remember_fact (per-bot)."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[(
                "location",
                "string",
                "The user's own address/area, as they stated it",
            )],
            &["location"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        // No bot identity is required or used: the location is about
        // the user, not about whichever bot happens to be told it.
        let raw = req_str(&args, "location")?;
        let location = raw.trim();
        if location.is_empty() {
            return Err(ToolError::InvalidArgs(
                "location is empty — pass the address text the user stated".to_string(),
            ));
        }
        if location.chars().count() > MAX_USER_LOCATION_CHARS {
            return Err(ToolError::InvalidArgs(format!(
                "location is too long (max {MAX_USER_LOCATION_CHARS} chars) — keep the address text as stated, without commentary"
            )));
        }
        write_user_location(Some(location))?;
        Ok(serde_json::json!({
            "saved": true,
            "location": location,
            "scope": "user-level (shared by all bots)",
        }))
    }
}

// ---------------------------------------------------------------------------
// get_current_location — the detection cascade.
// ---------------------------------------------------------------------------

/// How long a stored auto record counts as fresh: within this age
/// the cascade serves it without touching any live source.
pub const AUTO_LOCATION_FRESH_SECS: i64 = 24 * 3600;

/// One browser-geolocation fix from the calling bot's own browser.
#[derive(Debug, Clone, PartialEq)]
pub struct BrowserFix {
    pub lat: f64,
    pub lon: f64,
    pub accuracy_m: Option<f64>,
}

/// The sources the location cascade reads, abstracted so the cascade
/// is unit-testable with fakes — tests must never touch the network
/// or spawn the browser sidecar. Async sources return boxed futures
/// so implementors (production + test fakes) need no attribute macro.
pub trait LocationSources: Send + Sync {
    /// The user-stated location, if any.
    fn manual_location(&self) -> Option<String>;
    /// The stored auto-detected record, if any.
    fn auto_record(&self) -> Option<crate::storage::UserLocationAuto>;
    /// Whether auto-detection is enabled (absent flag = enabled).
    fn auto_enabled(&self) -> bool;
    /// Persist a freshly detected auto record (best-effort).
    fn store_auto(&self, record: &crate::storage::UserLocationAuto);
    /// Probe the calling bot's browser for a geolocation fix.
    fn browser_probe(
        &self,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<BrowserFix>> + Send + '_>>;
    /// Coarse location from the machine's public IP.
    fn ip_lookup(
        &self,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Option<super::geolocate::IpLocation>> + Send + '_>,
    >;
    /// Reverse-geocode coordinates to a compact label.
    fn reverse_geocode(
        &self,
        lat: f64,
        lon: f64,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<String>> + Send + '_>>;
}

/// Production sources: the live database, the calling bot's browser
/// (via the sidecar probe), and the keyless geo helpers.
struct DbLocationSources {
    bot_id: Option<String>,
}

impl LocationSources for DbLocationSources {
    fn manual_location(&self) -> Option<String> {
        read_user_location()
    }

    fn auto_record(&self) -> Option<crate::storage::UserLocationAuto> {
        read_user_location_auto()
    }

    fn auto_enabled(&self) -> bool {
        read_user_location_auto_enabled()
    }

    fn store_auto(&self, record: &crate::storage::UserLocationAuto) {
        // Best-effort: the fix is still returned to the model even if
        // persisting it fails.
        let _ = write_user_location_auto(Some(record));
    }

    fn browser_probe(
        &self,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<BrowserFix>> + Send + '_>> {
        Box::pin(async move {
            // No bot turn → no bot browser to probe.
            let bot_id = self.bot_id.as_ref()?;
            let probe = super::browser::probe_geolocation(bot_id).await.ok()?;
            if !probe.ok {
                return None;
            }
            Some(BrowserFix {
                lat: probe.lat?,
                lon: probe.lon?,
                accuracy_m: probe.accuracy_m,
            })
        })
    }

    fn ip_lookup(
        &self,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Option<super::geolocate::IpLocation>> + Send + '_>,
    > {
        Box::pin(super::geolocate::ip_lookup())
    }

    fn reverse_geocode(
        &self,
        lat: f64,
        lon: f64,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<String>> + Send + '_>> {
        Box::pin(super::geolocate::reverse_geocode(lat, lon))
    }
}

/// Build the found-result for an auto record, with provenance,
/// accuracy and age attached (the DISTANCES rule: a location claim
/// is only as good as its source + accuracy labels).
fn auto_location_result(auto: &crate::storage::UserLocationAuto, now: i64, stale: bool) -> Value {
    let mut out = serde_json::json!({
        "found": true,
        "location": auto.display_label(),
        "source": auto.source,
        "accuracy": auto.accuracy_label,
        "age_seconds": now.saturating_sub(auto.detected_at).max(0),
        "lat": auto.lat,
        "lon": auto.lon,
    });
    if stale {
        out["stale"] = Value::Bool(true);
    }
    out
}

/// Resolve the user's current location, in precedence order:
///
/// a. the user-stated location (always wins);
/// b. auto-detection disabled → nothing auto is consulted or returned;
/// c. a stored auto record ≤ 24 h old;
/// d. a fresh fix from the calling bot's browser (stored as
///    `auto-browser`);
/// e. a coarse IP lookup (stored as `auto-ip`);
/// f. a stored auto record older than 24 h, flagged `stale:true`;
/// g. nothing → `found:false` with what was tried.
pub async fn resolve_current_location(sources: &dyn LocationSources, now: i64) -> Value {
    // (a) The user's own stated location always wins.
    if let Some(manual) = sources
        .manual_location()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
    {
        return serde_json::json!({
            "found": true,
            "location": manual,
            "source": "explicit",
            "accuracy": "user-stated",
        });
    }

    // (b) Auto-detection OFF: never consult or serve auto sources.
    if !sources.auto_enabled() {
        return serde_json::json!({
            "found": false,
            "auto_enabled": false,
            "note": "automatic location detection is off and no user-stated location is \
                     saved — ask the user ONCE for their address or area, save it with \
                     set_user_location, then continue",
        });
    }

    let stored_auto = sources.auto_record();
    let stored_age = stored_auto
        .as_ref()
        .map(|a| now.saturating_sub(a.detected_at).max(0));

    // (c) Fresh stored auto record: serve without touching live sources.
    if let (Some(auto), Some(age)) = (stored_auto.as_ref(), stored_age) {
        if age <= AUTO_LOCATION_FRESH_SECS {
            return auto_location_result(auto, now, false);
        }
    }

    let mut tried: Vec<&str> = Vec::new();

    // (d) Browser probe: the calling bot's own browser, on the user's
    // own machine, with the permission granted through the normal
    // browser permission flow.
    match sources.browser_probe().await {
        Some(fix) => {
            let label = sources
                .reverse_geocode(fix.lat, fix.lon)
                .await
                .unwrap_or_else(|| format!("{:.5}, {:.5}", fix.lat, fix.lon));
            let accuracy_label =
                super::geolocate::derive_accuracy_label("auto-browser", fix.accuracy_m);
            let record = crate::storage::UserLocationAuto {
                label: Some(label),
                lat: Some(fix.lat),
                lon: Some(fix.lon),
                source: "auto-browser".to_string(),
                accuracy_m: fix.accuracy_m,
                accuracy_label,
                detected_at: now,
            };
            sources.store_auto(&record);
            return auto_location_result(&record, now, false);
        }
        None => tried.push("browser geolocation (no live page, no fix, or timed out)"),
    }

    // (e) IP fallback: coarse, city-level at best — the label says so.
    match sources.ip_lookup().await {
        Some(ip) => {
            let record = crate::storage::UserLocationAuto {
                label: Some(ip.label),
                lat: Some(ip.lat),
                lon: Some(ip.lon),
                source: "auto-ip".to_string(),
                accuracy_m: None,
                accuracy_label: super::geolocate::derive_accuracy_label("auto-ip", None),
                detected_at: now,
            };
            sources.store_auto(&record);
            return auto_location_result(&record, now, false);
        }
        None => tried.push("IP lookup"),
    }

    // (f) A stale stored record is still better than nothing — flagged.
    if let Some(auto) = stored_auto.as_ref() {
        return auto_location_result(auto, now, true);
    }

    // (g) Nothing produced a location.
    serde_json::json!({
        "found": false,
        "tried": tried,
        "note": "no location source produced a fix — ask the user ONCE for their \
                 address or area, save it with set_user_location, then continue",
    })
}

pub struct GetCurrentLocation;

#[async_trait]
impl Tool for GetCurrentLocation {
    fn name(&self) -> &str {
        "get_current_location"
    }
    fn description(&self) -> &str {
        "Get the USER's current location, auto-detected on THEIR OWN machine. \
         Resolution order: (1) the location the user stated (saved with \
         set_user_location) — always wins; (2) a recent auto-detected location; \
         (3) a fresh fix from your own browser's geolocation; (4) a coarse \
         city-level IP lookup. Every result carries its source and accuracy: \
         an \"auto-ip\" result is CITY-level only — never present it as the \
         user's street address. Fresh detections are saved (user-level, shared \
         by all bots) so later turns start with an anchor. Call this BEFORE \
         asking the user where they are for nearest / near-me requests. If it \
         returns found:false, ask ONCE for their address or area and save the \
         answer with set_user_location. Takes no arguments."
    }
    fn schema(&self) -> Value {
        schema_of(&[], &[])
    }
    async fn execute(&self, _args: Value) -> Result<Value, ToolError> {
        // The browser probe is scoped to the calling bot's browser;
        // outside a bot turn there is no browser to probe and the
        // cascade simply skips that step.
        let sources = DbLocationSources {
            bot_id: current_bot_id().ok(),
        };
        Ok(resolve_current_location(&sources, now_secs()).await)
    }
}

#[cfg(test)]
#[path = "memory_tests.rs"]
mod tests;
