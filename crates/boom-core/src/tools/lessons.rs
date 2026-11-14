//! Per-bot durable LESSONS — the closed learning loop.
//!
//! Before this module, Boom captured experience in several places
//! (memory facts, turn digests, finalize-gate bounces, staged skills)
//! but almost none of it ever reached a future prompt in a
//! task-relevant way: memory facts ride every turn unconditionally
//! (newest 30, task-blind), gate bounces teach the model for one turn
//! only, and digest errors are write-only. Lessons close the loop:
//!
//! - CAPTURE — the `record_lesson` tool (owner corrections and taught
//!   procedures apply immediately), plus machine drafting in the
//!   wiring layer (a tool that fails then succeeds in the same turn,
//!   a bounced finalize gate) which lands as a DRAFT the owner must
//!   approve before it can be injected.
//! - RETRIEVAL — at turn start (`resolve_bot_context`), the bot's
//!   ACTIVE lessons are ranked against the incoming request with the
//!   same IDF-weighted token scoring memory recall uses, and the top
//!   few are injected as a compact, budget-capped block in the
//!   VOLATILE TAIL of the system prompt (stable prefix untouched).
//! - LIFECYCLE — near-duplicate writes merge and bump confidence
//!   instead of duplicating; injection records usage; lessons unused
//!   for [`ARCHIVE_AFTER_SECS`] are archived (never injected, never
//!   deleted); learning can be switched off per bot.
//!
//! Storage follows the memory/goals pattern: one JSON file at
//! `$BOOM_HOME/bot_lessons.json`,
//! `{ "lessons": { "<bot_id>": [Lesson, ...] },
//!    "learning_enabled": { "<bot_id>": bool } }`.
//! Isolation is structural: every read/write is keyed by bot_id, and
//! retrieval only ever looks at the requesting bot's own list.
//!
//! EVERY write passes the secret shield first: a lesson whose text
//! (or tags/source) contains a tracked secret value is REFUSED —
//! never stored raw, never silently redacted into a half-lesson.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::memory::{fold_text, token_jaccard, tokenize};
use super::{opt_str, req_str, schema_of, Tool, ToolError};
use crate::groups::bot_factory::BOT_FACTORY_CONTEXT;
use crate::security::secret_shield::SecretShield;
use crate::server::state::boom_home_dir;

pub const MAX_LESSONS_PER_BOT: usize = 200;
pub const MAX_LESSON_CHARS: usize = 600;
/// Top lessons injected per turn.
pub const INJECT_MAX_LESSONS: usize = 5;
/// Hard character cap for the whole injected block.
pub const INJECT_BLOCK_CHARS: usize = 1_600;
/// Minimum relevance score (IDF-weighted share of query weight,
/// 0..~1.25 with the phrase bonus) for a lesson to be injected.
pub const INJECT_MIN_SCORE: f64 = 0.12;
/// Unused for this long (90 days) → archived at the next retrieval.
pub const ARCHIVE_AFTER_SECS: i64 = 90 * 24 * 3600;
/// Token Jaccard at/above which a new lesson merges into an existing
/// one instead of duplicating (tighter than the extracted-fact 0.75:
/// lessons are procedures, so merging must be more certain).
pub const MERGE_JACCARD: f64 = 0.8;
/// Bonus added when a lesson contains the whole folded query phrase.
const PHRASE_BONUS: f64 = 0.25;

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LessonKind {
    /// The owner corrected the bot ("no — do it this way").
    OwnerCorrection,
    /// A tool/approach failed, then a fix worked (machine-drafted).
    FailureFix,
    /// The owner demonstrated a procedure in-session.
    Demonstrated,
    /// The owner explicitly taught a preference/procedure.
    Taught,
    /// A finalize gate (F2/N3/P4) bounced the turn (machine-drafted).
    GateLesson,
}

impl LessonKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            LessonKind::OwnerCorrection => "owner_correction",
            LessonKind::FailureFix => "failure_fix",
            LessonKind::Demonstrated => "demonstrated",
            LessonKind::Taught => "taught",
            LessonKind::GateLesson => "gate_lesson",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim() {
            "owner_correction" => Some(LessonKind::OwnerCorrection),
            "failure_fix" => Some(LessonKind::FailureFix),
            "demonstrated" => Some(LessonKind::Demonstrated),
            "taught" => Some(LessonKind::Taught),
            "gate_lesson" => Some(LessonKind::GateLesson),
            _ => None,
        }
    }

    /// Owner-origin kinds apply immediately; machine-drafted kinds
    /// (failure/gate) must wait for the owner's review.
    pub fn owner_origin(&self) -> bool {
        matches!(
            self,
            LessonKind::OwnerCorrection | LessonKind::Demonstrated | LessonKind::Taught
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LessonStatus {
    /// Machine-drafted, waiting for the owner. NEVER injected.
    Draft,
    /// Approved (or owner-stated). Eligible for injection.
    Active,
    /// Stale (unused too long). Kept for the owner, never injected.
    Archived,
}

impl LessonStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            LessonStatus::Draft => "draft",
            LessonStatus::Active => "active",
            LessonStatus::Archived => "archived",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Lesson {
    pub id: String,
    pub text: String,
    pub kind: LessonKind,
    pub status: LessonStatus,
    /// Evidence pointer: session/turn reference, the tool pair that
    /// failed-then-worked, the gate that bounced — never a model's
    /// bare claim.
    pub source: String,
    /// Task signature: folded tokens/tags describing WHEN this
    /// lesson applies (tool names, task words).
    #[serde(default)]
    pub tags: Vec<String>,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default)]
    pub last_used_at: i64,
    #[serde(default)]
    pub use_count: u32,
    /// 0..=1. Owner-stated starts at 1.0, machine drafts at 0.5,
    /// approval raises a draft to 0.8, a merged re-statement adds
    /// +0.1 (capped at 1.0).
    #[serde(default = "default_confidence")]
    pub confidence: f64,
}

fn default_confidence() -> f64 {
    0.5
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct LessonsFile {
    #[serde(default)]
    lessons: HashMap<String, Vec<Lesson>>,
    #[serde(default)]
    learning_enabled: HashMap<String, bool>,
}

/// Input for one lesson write (already validated by callers or here).
#[derive(Debug, Clone)]
pub struct NewLesson {
    pub text: String,
    pub kind: LessonKind,
    pub source: String,
    pub tags: Vec<String>,
}

// ---------------------------------------------------------------------------
// Storage plumbing (path-parameterised, like memory's *_at helpers)
// ---------------------------------------------------------------------------

fn lessons_path() -> PathBuf {
    boom_home_dir().join("bot_lessons.json")
}

fn load_all_at(path: &Path) -> LessonsFile {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_all_at(path: &Path, data: &LessonsFile) -> Result<(), ToolError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let body = serde_json::to_string_pretty(data)
        .map_err(|e| ToolError::Other(format!("lesson encode: {e}")))?;
    std::fs::write(path, body)?;
    Ok(())
}

/// Serializes every load→mutate→save cycle on the lesson store.
/// Tool calls in one model step run CONCURRENTLY (parallel_tools
/// defaults on), and two bots' turns can write at the same time;
/// without this lock, simultaneous writers each load the same
/// snapshot and the last save silently drops the other's lesson
/// (observed live 2026-11-14: a teach turn issued 3 `record_lesson`
/// calls in one step and only 2 lessons landed). Every mutator
/// below takes the guard for its whole read-modify-write; mutators
/// never call each other, so a plain Mutex cannot deadlock here.
static STORE_WRITE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn store_write_lock() -> std::sync::MutexGuard<'static, ()> {
    STORE_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

static LESSON_COUNTER: AtomicU64 = AtomicU64::new(0);

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn lesson_id() -> String {
    let n = LESSON_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("les_{}_{}_{}", now_secs(), std::process::id(), n)
}

/// Folded comparison key (diacritic-folded, whitespace-collapsed) —
/// the same normalisation memory facts dedupe with.
fn dedupe_key(text: &str) -> String {
    fold_text(text).split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Normalise caller tags into the stored task signature: folded,
/// deduped, short tokens dropped, capped.
fn normalize_tags(tags: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for t in tags {
        for tok in tokenize(t) {
            if !out.contains(&tok) {
                out.push(tok);
            }
        }
        if out.len() >= 12 {
            break;
        }
    }
    out.truncate(12);
    out
}

/// The one shield gate every lesson write passes. A hit REFUSES the
/// write: storing a redacted half-lesson would teach the bot a
/// corrupted procedure, and storing it raw would leak the secret
/// into every future prompt.
fn ensure_no_secret(shield: &SecretShield, text: &str, source: &str, tags: &[String]) -> Result<(), ToolError> {
    let joined_tags = tags.join(" ");
    for field in [text, source, joined_tags.as_str()] {
        if let Some(class) = shield.first_hit(field) {
            return Err(ToolError::Blocked(format!(
                "lesson refused: it contains a tracked secret ({}) — lessons are injected into future prompts and must never carry secret values; rephrase without the value",
                class.label()
            )));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Reads
// ---------------------------------------------------------------------------

pub fn list_lessons_at(path: &Path, bot_id: &str) -> Vec<Lesson> {
    load_all_at(path).lessons.remove(bot_id).unwrap_or_default()
}

pub fn list_lessons(bot_id: &str) -> Vec<Lesson> {
    list_lessons_at(&lessons_path(), bot_id)
}

pub fn learning_enabled_at(path: &Path, bot_id: &str) -> bool {
    // Default ON: learning is the point of the feature; the owner
    // turns it off per bot in the Learnings queue.
    load_all_at(path)
        .learning_enabled
        .get(bot_id)
        .copied()
        .unwrap_or(true)
}

pub fn learning_enabled(bot_id: &str) -> bool {
    learning_enabled_at(&lessons_path(), bot_id)
}

pub fn set_learning_enabled_at(path: &Path, bot_id: &str, enabled: bool) -> Result<(), ToolError> {
    let _write_guard = store_write_lock();
    let mut all = load_all_at(path);
    all.learning_enabled.insert(bot_id.to_string(), enabled);
    save_all_at(path, &all)
}

pub fn set_learning_enabled(bot_id: &str, enabled: bool) -> Result<(), ToolError> {
    set_learning_enabled_at(&lessons_path(), bot_id, enabled)
}

// ---------------------------------------------------------------------------
// Writes (L2 capture + L3 lifecycle)
// ---------------------------------------------------------------------------

/// Outcome of a lesson write: the stored lesson, and whether it
/// merged into an existing one (dedup) instead of being created.
#[derive(Debug, Clone)]
pub struct WriteOutcome {
    pub lesson: Lesson,
    pub merged: bool,
}

pub fn add_lesson_at(
    path: &Path,
    bot_id: &str,
    new: &NewLesson,
    shield: &SecretShield,
) -> Result<WriteOutcome, ToolError> {
    add_lesson_at_now(path, bot_id, new, shield, now_secs())
}

pub fn add_lesson_at_now(
    path: &Path,
    bot_id: &str,
    new: &NewLesson,
    shield: &SecretShield,
    now: i64,
) -> Result<WriteOutcome, ToolError> {
    let _write_guard = store_write_lock();
    let text = new.text.trim();
    if text.is_empty() {
        return Err(ToolError::InvalidArgs("lesson text is empty".to_string()));
    }
    if text.chars().count() > MAX_LESSON_CHARS {
        return Err(ToolError::InvalidArgs(format!(
            "lesson is too long (max {MAX_LESSON_CHARS} chars) — distil it to the rule that matters"
        )));
    }
    let tags = normalize_tags(&new.tags);
    ensure_no_secret(shield, text, &new.source, &tags)?;

    let mut all = load_all_at(path);
    let lessons = all.lessons.entry(bot_id.to_string()).or_default();

    // Dedup/merge: same folded key, or near-identical tokens, against
    // any non-archived lesson of THIS bot. Merging bumps confidence
    // and unions the task signature; an owner re-statement promotes
    // a draft to active (the owner just said it again, in person).
    let key = dedupe_key(text);
    let tokens: HashSet<String> = tokenize(text).into_iter().collect();
    if let Some(existing) = lessons.iter_mut().find(|l| {
        l.status != LessonStatus::Archived
            && (dedupe_key(&l.text) == key
                || token_jaccard(&tokens, &tokenize(&l.text).into_iter().collect()) >= MERGE_JACCARD)
    }) {
        existing.confidence = (existing.confidence + 0.1).min(1.0);
        existing.updated_at = now;
        for t in &tags {
            if !existing.tags.contains(t) {
                existing.tags.push(t.clone());
            }
        }
        if new.kind.owner_origin() && existing.status == LessonStatus::Draft {
            existing.status = LessonStatus::Active;
        }
        let merged = existing.clone();
        save_all_at(path, &all)?;
        return Ok(WriteOutcome { lesson: merged, merged: true });
    }

    if lessons.len() >= MAX_LESSONS_PER_BOT {
        return Err(ToolError::Other(format!(
            "lesson store is full ({MAX_LESSONS_PER_BOT}) — delete stale lessons first"
        )));
    }
    let lesson = Lesson {
        id: lesson_id(),
        text: text.to_string(),
        kind: new.kind,
        status: if new.kind.owner_origin() {
            LessonStatus::Active
        } else {
            LessonStatus::Draft
        },
        source: new.source.clone(),
        tags,
        created_at: now,
        updated_at: now,
        last_used_at: 0,
        use_count: 0,
        confidence: if new.kind.owner_origin() { 1.0 } else { 0.5 },
    };
    lessons.push(lesson.clone());
    save_all_at(path, &all)?;
    Ok(WriteOutcome { lesson, merged: false })
}

/// Default-home + global-shield write used by the tool and wiring.
pub fn add_lesson(bot_id: &str, new: &NewLesson) -> Result<WriteOutcome, ToolError> {
    add_lesson_at(&lessons_path(), bot_id, new, &crate::security::secret_shield::shield())
}

/// Approve a draft: it becomes injectable, confidence raised to 0.8
/// (owner-endorsed, but machine-worded).
pub fn approve_lesson_at(path: &Path, bot_id: &str, id: &str) -> Result<Option<Lesson>, ToolError> {
    let _write_guard = store_write_lock();
    let mut all = load_all_at(path);
    let Some(lessons) = all.lessons.get_mut(bot_id) else {
        return Ok(None);
    };
    let Some(lesson) = lessons.iter_mut().find(|l| l.id == id) else {
        return Ok(None);
    };
    lesson.status = LessonStatus::Active;
    lesson.confidence = lesson.confidence.max(0.8);
    lesson.updated_at = now_secs();
    let out = lesson.clone();
    save_all_at(path, &all)?;
    Ok(Some(out))
}

pub fn approve_lesson(bot_id: &str, id: &str) -> Result<Option<Lesson>, ToolError> {
    approve_lesson_at(&lessons_path(), bot_id, id)
}

/// Reject/delete one lesson of this bot (any status). Returns false
/// when it does not exist FOR THIS BOT — an id from another bot is
/// simply not found, never deleted across the isolation boundary.
pub fn delete_lesson_at(path: &Path, bot_id: &str, id: &str) -> Result<bool, ToolError> {
    let _write_guard = store_write_lock();
    let mut all = load_all_at(path);
    let Some(lessons) = all.lessons.get_mut(bot_id) else {
        return Ok(false);
    };
    let before = lessons.len();
    lessons.retain(|l| l.id != id);
    let removed = lessons.len() != before;
    if removed {
        save_all_at(path, &all)?;
    }
    Ok(removed)
}

pub fn delete_lesson(bot_id: &str, id: &str) -> Result<bool, ToolError> {
    delete_lesson_at(&lessons_path(), bot_id, id)
}

/// Archive ACTIVE lessons unused for longer than
/// [`ARCHIVE_AFTER_SECS`] (age measured from last use, or creation
/// when never used). Archived lessons stay listed for the owner but
/// are never injected and never deleted by the system. Returns how
/// many were archived.
pub fn archive_stale_at(path: &Path, bot_id: &str, now: i64) -> Result<usize, ToolError> {
    let _write_guard = store_write_lock();
    let mut all = load_all_at(path);
    let Some(lessons) = all.lessons.get_mut(bot_id) else {
        return Ok(0);
    };
    let mut n = 0;
    for l in lessons.iter_mut() {
        if l.status != LessonStatus::Active {
            continue;
        }
        let last = l.last_used_at.max(l.created_at);
        if now - last > ARCHIVE_AFTER_SECS {
            l.status = LessonStatus::Archived;
            l.updated_at = now;
            n += 1;
        }
    }
    if n > 0 {
        save_all_at(path, &all)?;
    }
    Ok(n)
}

/// Record that lessons were actually injected into a turn: bumps
/// use_count and last_used_at. Only ids belonging to this bot move.
pub fn record_lesson_use_at(path: &Path, bot_id: &str, ids: &[String], now: i64) -> Result<(), ToolError> {
    if ids.is_empty() {
        return Ok(());
    }
    let _write_guard = store_write_lock();
    let mut all = load_all_at(path);
    let Some(lessons) = all.lessons.get_mut(bot_id) else {
        return Ok(());
    };
    let mut changed = false;
    for l in lessons.iter_mut() {
        if ids.contains(&l.id) {
            l.use_count += 1;
            l.last_used_at = now;
            changed = true;
        }
    }
    if changed {
        save_all_at(path, &all)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Retrieval (L1)
// ---------------------------------------------------------------------------

/// A lesson paired with its relevance score for one query.
#[derive(Debug, Clone)]
pub struct ScoredLesson {
    pub lesson: Lesson,
    pub score: f64,
}

/// Rank a bot's ACTIVE lessons against `query`: IDF-weighted share
/// of distinct query tokens present in the lesson's text + tags
/// (the same scoring family as `memory::rank_facts`, computed over
/// this bot's own lesson corpus), plus the phrase bonus, plus a
/// small confidence term so equally-relevant lessons prefer the
/// better-attested one. Pure: no writes, no usage recording.
///
/// Two adaptations from the fact ranker, both forced by lesson
/// corpora being SMALL (a new bot has one lesson): the share's
/// denominator counts only query tokens the corpus knows at all —
/// unknown tokens are about other things and must not tank a
/// lesson that fully covers the known part — and a lesson needs
/// either two matched tokens or one matched token from its own
/// tags (the deliberate task signature) to rank at all, so a
/// single generic word ("file") cannot pull a lesson in alone.
pub fn rank_lessons(lessons: &[Lesson], query: &str) -> Vec<ScoredLesson> {
    let active: Vec<&Lesson> = lessons
        .iter()
        .filter(|l| l.status == LessonStatus::Active)
        .collect();
    let query_tokens: Vec<String> = {
        let mut seen = HashSet::new();
        tokenize(query)
            .into_iter()
            .filter(|t| seen.insert(t.clone()))
            .collect()
    };
    if query_tokens.is_empty() || active.is_empty() {
        return Vec::new();
    }
    let haystack = |l: &Lesson| -> HashSet<String> {
        let mut s: HashSet<String> = tokenize(&l.text).into_iter().collect();
        for t in &l.tags {
            s.insert(t.clone());
        }
        s
    };
    let sets: Vec<HashSet<String>> = active.iter().map(|l| haystack(l)).collect();
    let n = active.len() as f64;
    let idf = |t: &str| -> f64 {
        let df = sets.iter().filter(|s| s.contains(t)).count() as f64;
        (1.0 + (n - df + 0.5) / (df + 0.5)).ln().max(0.0)
    };
    // Denominator: only query tokens present SOMEWHERE in the corpus.
    let total_weight: f64 = query_tokens
        .iter()
        .filter(|t| sets.iter().any(|s| s.contains(t.as_str())))
        .map(|t| idf(t))
        .sum();
    if total_weight <= 0.0 {
        return Vec::new();
    }
    let folded_query = fold_text(query.trim());
    let mut scored: Vec<ScoredLesson> = active
        .iter()
        .zip(sets.iter())
        .filter_map(|(lesson, tokens)| {
            let matched_tokens: Vec<&String> = query_tokens
                .iter()
                .filter(|t| tokens.contains(t.as_str()))
                .collect();
            if matched_tokens.is_empty() {
                return None;
            }
            let phrase_hit = !folded_query.is_empty()
                && fold_text(&lesson.text).contains(&folded_query);
            let tag_hit = matched_tokens.iter().any(|t| lesson.tags.contains(*t));
            if matched_tokens.len() < 2 && !tag_hit && !phrase_hit {
                return None;
            }
            let matched: f64 = matched_tokens.iter().map(|t| idf(t)).sum();
            let mut score = matched / total_weight;
            if phrase_hit {
                score += PHRASE_BONUS;
            }
            score += lesson.confidence * 0.05;
            Some(ScoredLesson { lesson: (*lesson).clone(), score })
        })
        .collect();
    scored.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.lesson.created_at.cmp(&a.lesson.created_at))
    });
    scored
}

/// The injected prompt block for one turn, or None when learning is
/// off for this bot or nothing relevant clears the floor. Side
/// effects (by design — this IS the turn path): stale lessons are
/// archived opportunistically, and injected lessons record their use.
/// The block is hard-capped at [`INJECT_BLOCK_CHARS`]; lessons are
/// added whole, never cut mid-sentence.
pub fn lessons_prompt_block_at(path: &Path, bot_id: &str, query: &str) -> Option<String> {
    if !learning_enabled_at(path, bot_id) {
        return None;
    }
    let now = now_secs();
    let _ = archive_stale_at(path, bot_id, now);
    let lessons = list_lessons_at(path, bot_id);
    let ranked = rank_lessons(&lessons, query);
    let picked: Vec<&ScoredLesson> = ranked
        .iter()
        .filter(|s| s.score >= INJECT_MIN_SCORE)
        .take(INJECT_MAX_LESSONS)
        .collect();
    if picked.is_empty() {
        return None;
    }
    let mut block = String::from(
        "## Lessons you have learned (this bot only)\n\
         Relevant lessons from your own earlier experience — owner corrections, \
         fixes that worked, procedures you were taught. Follow them for this \
         task. If the owner's CURRENT instruction conflicts with a lesson, the \
         current instruction wins and the lesson should be updated. When the \
         owner corrects you or teaches you something new in THIS turn, record \
         it with record_lesson so it survives.\n",
    );
    let mut used_ids: Vec<String> = Vec::new();
    for s in &picked {
        let line = format!(
            "- [{}] {}\n",
            s.lesson.kind.as_str(),
            s.lesson.text.trim()
        );
        if block.chars().count() + line.chars().count() > INJECT_BLOCK_CHARS {
            break;
        }
        block.push_str(&line);
        used_ids.push(s.lesson.id.clone());
    }
    if used_ids.is_empty() {
        return None;
    }
    let _ = record_lesson_use_at(path, bot_id, &used_ids, now);
    Some(block.trim_end().to_string())
}

pub fn lessons_prompt_block(bot_id: &str, query: &str) -> Option<String> {
    lessons_prompt_block_at(&lessons_path(), bot_id, query)
}

/// One-line "learning is on but empty" hint, injected when a bot has
/// no active lessons yet so the model knows `record_lesson` exists —
/// the same discoverability pattern as memory's empty hint.
pub const LESSONS_EMPTY_HINT: &str = "## Learning from experience\n\
    You have a lesson tool (record_lesson). When the owner corrects how you do \
    something, or teaches you a preference or procedure, record it as a lesson \
    in the same turn — do not just promise to remember. Relevant lessons are \
    shown to you automatically at the start of future turns.";

/// The block `resolve_bot_context` seats in the volatile tail: the
/// relevant-lessons block when there are picks, the empty hint when
/// the bot has no active lessons at all, None when learning is off
/// or the bot only has drafts/archived lessons.
pub fn lessons_section_at(path: &Path, bot_id: &str, query: &str) -> Option<String> {
    if !learning_enabled_at(path, bot_id) {
        return None;
    }
    if let Some(block) = lessons_prompt_block_at(path, bot_id, query) {
        return Some(block);
    }
    let lessons = list_lessons_at(path, bot_id);
    if lessons.is_empty() {
        return Some(LESSONS_EMPTY_HINT.to_string());
    }
    None
}

pub fn lessons_section(bot_id: &str, query: &str) -> Option<String> {
    lessons_section_at(&lessons_path(), bot_id, query)
}

// ---------------------------------------------------------------------------
// L2 — machine drafting (failure→fix, gate bounces)
// ---------------------------------------------------------------------------

/// Whether a recorded tool observation represents a failure — the
/// same two shapes the trajectory digest recognises
/// (`harness::trajectory::step_error`): harness failures start with
/// `Error`, registry failures are the `{"error": ...}` envelope.
fn observation_error(observation: &str) -> Option<String> {
    let obs = observation.trim();
    let message = if obs.starts_with("Error") {
        obs.to_string()
    } else if let Ok(v) = serde_json::from_str::<Value>(obs) {
        match v.get("error") {
            Some(Value::String(s)) => s.clone(),
            Some(other) if !other.is_null() => other.to_string(),
            _ => return None,
        }
    } else {
        return None;
    };
    let first_line = message.lines().next().unwrap_or("").trim();
    Some(first_line.chars().take(200).collect())
}

/// Draft failure_fix lessons from one turn's recorded steps
/// (`(tool_name, observation)` in call order): for each tool that
/// FAILED and later SUCCEEDED in the same turn, one draft naming
/// the failure and the recovery fact. Purely mechanical — the draft
/// claims nothing about WHY the retry worked, only that the failure
/// is survivable and a retry with adjusted input succeeded. At most
/// one draft per tool, at most two per turn (a chaotic turn should
/// not flood the review queue).
pub fn failure_fix_drafts(session_id: &str, steps: &[(String, Option<String>)]) -> Vec<NewLesson> {
    let mut failed: Vec<(String, String)> = Vec::new(); // (tool, error) first failure per tool
    let mut recovered: Vec<String> = Vec::new();
    for (tool, observation) in steps {
        let Some(obs) = observation else { continue };
        match observation_error(obs) {
            Some(err) => {
                if !failed.iter().any(|(t, _)| t == tool) {
                    failed.push((tool.clone(), err));
                }
            }
            None => {
                if failed.iter().any(|(t, _)| t == tool) && !recovered.contains(tool) {
                    recovered.push(tool.clone());
                }
            }
        }
    }
    failed
        .into_iter()
        .filter(|(tool, _)| recovered.contains(tool))
        .take(2)
        .map(|(tool, err)| NewLesson {
            text: format!(
                "The tool `{tool}` can fail with: {err}. Do not give up when this happens — a later `{tool}` call in the same turn succeeded, so adjust the arguments and retry."
            ),
            kind: LessonKind::FailureFix,
            source: format!("turn-digest:{session_id}"),
            tags: tokenize(&tool),
        })
        .collect()
}

/// The mechanical draft for a bounced finalize gate. The text is
/// the gate's own rule restated as the bot's experience — the bounce
/// is the evidence (`source` names the gate and session).
pub fn gate_lesson(gate: &str, session_id: &str) -> Option<NewLesson> {
    let (text, tags): (&str, &[&str]) = match gate {
        "research" => (
            "When answering from web research, cite only sources actually opened this turn (web_fetch, web_scrape or the browser). A source that was not opened must not be cited — label the claim unverified instead.",
            &["research", "citation", "web_fetch", "web_scrape"],
        ),
        "transcript" => (
            "Never present a timestamped segment list for a video unless youtube_transcript actually returned cues this turn. When no transcript could be obtained, say so plainly instead of reconstructing timestamps.",
            &["youtube", "transcript", "video"],
        ),
        "goal_evidence" => (
            "Only mark a goal step done with an evidence pointer produced by this turn's own work — a file written, a URL opened, a tool result. A step without such evidence must be reported as not complete.",
            &["goal", "evidence", "goal_progress"],
        ),
        _ => return None,
    };
    Some(NewLesson {
        text: text.to_string(),
        kind: LessonKind::GateLesson,
        source: format!("gate:{gate}:{session_id}"),
        tags: tags.iter().map(|s| s.to_string()).collect(),
    })
}

/// Draft a gate lesson for the current turn's bot, best-effort:
/// called from the harness bounce sites; any failure (no bot
/// context, shield refusal, full store) is swallowed — drafting a
/// lesson must never change the turn's behaviour.
pub fn draft_gate_lesson(gate: &str, session_id: &str) {
    let Ok(bot_id) = BOT_FACTORY_CONTEXT.try_with(|ctx| ctx.requester_bot_id.clone()) else {
        return;
    };
    if bot_id.is_empty() || !learning_enabled(&bot_id) {
        return;
    }
    if let Some(new) = gate_lesson(gate, session_id) {
        let _ = add_lesson(&bot_id, &new);
    }
}

// ---------------------------------------------------------------------------
// L4 — skill distillation proposal
// ---------------------------------------------------------------------------

/// Count ACTIVE lessons per shared tag; returns the strongest tag
/// cluster at/above `min_cluster` (default 3) as (tag, lessons), or
/// None. Pure — the caller decides whether to stage a draft skill.
pub fn strongest_lesson_cluster(lessons: &[Lesson], min_cluster: usize) -> Option<(String, Vec<Lesson>)> {
    let mut by_tag: HashMap<String, Vec<Lesson>> = HashMap::new();
    for l in lessons.iter().filter(|l| l.status == LessonStatus::Active) {
        for t in &l.tags {
            by_tag.entry(t.clone()).or_default().push(l.clone());
        }
    }
    by_tag
        .into_iter()
        .filter(|(_, v)| v.len() >= min_cluster)
        .max_by_key(|(_, v)| v.len())
        .map(|(tag, v)| (tag, v))
}

/// Check this bot for a distillable cluster and, when one exists and
/// no skill with the derived name is already staged/installed, stage
/// a draft skill through the existing pipeline (`stage_skill_content`
/// — security-scanned, owner-approved before it can ever run).
/// Returns the staged skill name when a proposal was made. The draft
/// body is assembled mechanically from the lessons themselves —
/// no model call, no invented steps.
pub fn maybe_distill_skill(bot_id: &str) -> Option<String> {
    let lessons = list_lessons(bot_id);
    let (tag, cluster) = strongest_lesson_cluster(&lessons, 3)?;
    let name = format!("learned-{tag}");
    // One proposal per cluster: if a skill of this name already
    // exists (staged or installed), do not re-propose every turn.
    if crate::tools::skills::list_staged_skills().iter().any(|s| s.name == name)
        || crate::tools::skills::find_skill_dir(&name).is_some()
    {
        return None;
    }
    let mut body = format!(
        "# Learned {tag} Skill\n\nDistilled from {} lessons this bot learned about \"{tag}\". \
         Follow each lesson as a rule of the procedure:\n\n",
        cluster.len()
    );
    for l in &cluster {
        body.push_str(&format!("- ({}) {}\n", l.kind.as_str(), l.text.trim()));
    }
    body.push_str(
        "\n## Verification\nCheck the result against each rule above before reporting done.\n",
    );
    let description = format!("Procedures this bot learned for {tag} tasks.");
    let meta = crate::tools::skills::stage_skill_content(
        &name,
        &description,
        &body,
        &format!("lesson-distillation:{bot_id}:{tag}"),
    )
    .ok()?;
    Some(meta.name)
}

// ---------------------------------------------------------------------------
// Tools
// ---------------------------------------------------------------------------

fn current_bot_id() -> Result<String, ToolError> {
    BOT_FACTORY_CONTEXT
        .try_with(|ctx| ctx.requester_bot_id.clone())
        .map_err(|_| ToolError::Other("lesson tools only work inside a bot conversation".to_string()))
}

fn current_session_id() -> Option<String> {
    super::plan::PLAN_CONTEXT
        .try_with(|ctx| ctx.session_id.clone())
        .ok()
        .filter(|s| !s.trim().is_empty())
}

pub fn lesson_json(l: &Lesson) -> Value {
    serde_json::json!({
        "id": l.id,
        "text": l.text,
        "kind": l.kind.as_str(),
        "status": l.status.as_str(),
        "source": l.source,
        "tags": l.tags,
        "created_at": l.created_at,
        "updated_at": l.updated_at,
        "last_used_at": l.last_used_at,
        "use_count": l.use_count,
        "confidence": (l.confidence * 100.0).round() / 100.0,
    })
}

pub struct RecordLesson;

#[async_trait]
impl Tool for RecordLesson {
    fn name(&self) -> &str {
        "record_lesson"
    }
    fn description(&self) -> &str {
        "Record a durable LESSON for your future self: something this conversation taught you \
         about HOW to do tasks — an owner correction ('no, do it this way'), a taught preference \
         or procedure, or a demonstrated workflow. Lessons are ranked against future requests and \
         the relevant ones are shown to you at the start of later turns, across sessions. Write \
         the lesson as the RULE to follow (not a transcript), and pass `tags`: the task words and \
         tool names it applies to. Owner corrections and taught lessons apply immediately. For \
         durable facts about the user (names, preferences about THEM) use remember_fact instead. \
         Never put a secret value (key, token, password) in a lesson — it will be refused."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("text", "string", "The lesson as a rule to follow, one or two sentences"),
                (
                    "kind",
                    "string",
                    "owner_correction | taught | demonstrated (default owner_correction)",
                ),
                (
                    "tags",
                    "string",
                    "Comma-separated task words / tool names this lesson applies to (its task signature)",
                ),
            ],
            &["text"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let bot_id = current_bot_id()?;
        if !learning_enabled(&bot_id) {
            return Err(ToolError::Other(
                "learning is switched OFF for this bot (owner setting in the Learnings queue) — the lesson was not recorded".to_string(),
            ));
        }
        let text = req_str(&args, "text")?;
        let kind = LessonKind::parse(opt_str(&args, "kind", "owner_correction"))
            .filter(|k| k.owner_origin())
            .unwrap_or(LessonKind::OwnerCorrection);
        let tags: Vec<String> = opt_str(&args, "tags", "")
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let source = match current_session_id() {
            Some(s) => format!("session:{s}"),
            None => "record_lesson".to_string(),
        };
        let outcome = add_lesson(&bot_id, &NewLesson { text, kind, source, tags })?;
        // A new active lesson may complete a distillable cluster.
        let distilled = if outcome.lesson.status == LessonStatus::Active {
            maybe_distill_skill(&bot_id)
        } else {
            None
        };
        Ok(serde_json::json!({
            "saved": true,
            "merged": outcome.merged,
            "lesson": lesson_json(&outcome.lesson),
            "distilled_skill_staged": distilled,
            "note": "This lesson will be shown to you automatically at the start of future turns whose requests match its tags/text.",
        }))
    }
}

pub struct ListLessons;

#[async_trait]
impl Tool for ListLessons {
    fn name(&self) -> &str {
        "list_lessons"
    }
    fn description(&self) -> &str {
        "List YOUR lessons (the rules you have learned), most relevant first when a `query` is \
         given. Shows each lesson's status: active lessons are injected into future turns, \
         draft lessons are waiting for the owner's approval, archived ones are stale."
    }
    fn schema(&self) -> Value {
        schema_of(&[("query", "string", "Optional task description to rank lessons against")], &[])
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let bot_id = current_bot_id()?;
        let query = opt_str(&args, "query", "");
        let all = list_lessons(&bot_id);
        let lessons: Vec<Value> = if query.trim().is_empty() {
            all.iter().map(lesson_json).collect()
        } else {
            let mut out: Vec<Value> = rank_lessons(&all, query)
                .into_iter()
                .map(|s| {
                    let mut v = lesson_json(&s.lesson);
                    v["score"] = serde_json::json!((s.score * 10_000.0).round() / 10_000.0);
                    v
                })
                .collect();
            // Drafts/archived are not ranked for injection but the
            // bot should still see they exist.
            for l in all.iter().filter(|l| l.status != LessonStatus::Active) {
                out.push(lesson_json(l));
            }
            out
        };
        Ok(serde_json::json!({
            "count": lessons.len(),
            "learning_enabled": learning_enabled(&bot_id),
            "lessons": lessons,
        }))
    }
}

#[cfg(test)]
#[path = "lessons_tests.rs"]
mod tests;
