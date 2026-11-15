//! Anti-loop guard for the ReAct loop ("repeat guard") — P1:
//! detection + shadow logging; P3: enforcement behind the mode.
//!
//! Design: `boom-ts-bridges/repeat-guard/DESIGN.md` (Son,
//! 2026-11-15). The original [`super::react::TurnController`] only
//! compares a step's whole call signature with the immediately
//! previous step, so alternating loops (A→B→A→B), successful-but-
//! useless repeats (polling a state that never changes) and
//! dead-call retries all slip past it, it cannot tell a dead error
//! from a transient one, and it cuts without warning. This module
//! is the per-call, cross-step detector built to replace its
//! detection role:
//!
//! - every tool call gets a fingerprint (tool name + canonical,
//!   secret-masked args) and every result a reduced fingerprint;
//! - a step "progresses" when it produces something this turn has
//!   not seen — P1 progress sources only (DESIGN §9.7): a result
//!   fingerprint novel to the whole turn (novelty judged turn-wide,
//!   so varying the args while the answers stay the same is still
//!   no progress), an image-bearing result, or the turn's named
//!   deliverable changing content;
//! - errors are classified Deterministic / Transient / Unknown
//!   from three prioritised sources (DESIGN §9.1): a label the
//!   dispatch layer attaches at the source, a hint the tool itself
//!   declares, or — last and least trusted — a text heuristic
//!   that can only ever yield Transient or Unknown, so a
//!   heuristic-only error can never on its own justify a STOP;
//! - three signals are tracked across the whole turn: dead-call
//!   (the same call failing Deterministic again and again),
//!   same-answer (the same call returning the identical result),
//!   no-progress (consecutive results with no progress bit
//!   anywhere — the signal that catches alternating loops);
//! - intervention is a ladder (DESIGN §9.4): NOTE when a streak
//!   crosses its soft threshold, REFUSE when the noted fingerprint
//!   is dispatched again, STOP when it is dispatched yet again.
//!   Thresholds are *functions* of the turn's step budget plus —
//!   from P4 — a learned per-(bot, tool) baseline; the only
//!   constants are the prior ratios and the safety floor/ceiling
//!   in [`PRIORS`], each with its reason stated.
//!
//! SCOPE (honest): the guard DETECTS and LOGS in every mode —
//! every NOTE / REFUSE / STOP decision is appended to
//! `$BOOM_HOME/loop_guard/shadow.jsonl`. In `shadow` mode — the
//! default, and the mode this code ships with — nothing is
//! blocked and the old `TurnController` still holds stopping
//! authority. P3 adds ENFORCEMENT behind `active` only: a NOTE
//! is injected into the conversation as a system note, a REFUSE
//! blocks the repeated call at dispatch (it never runs; the
//! model gets the refusal as the call's observation), and a STOP
//! ends the turn through the existing truthful-abort path with
//! `early_exit:loop_guard:<signal>` (DESIGN §9.3). Flipping the
//! persisted default from `shadow` to `active` is the graduation
//! act of DESIGN §Lớp 4.3 and needs Son's approval of the shadow
//! report — it is a settings change, not a code change, and it
//! has NOT been made. The learning layer (stats store, EWMA
//! baselines, adjustments log) is P4; the verification battery
//! is P2.
//!
//! State lives per turn in `Shared` behind a `Mutex` (DESIGN
//! §9.2): dispatch is parallel (JoinSet) and cannot reach the
//! `ReActLoop`, so the pre-run check-and-record happens here,
//! atomically under the lock, on the shared dispatch path every
//! surface (chat, subagent, council worker) flows through.

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::security::SecretShield;

// ---------------------------------------------------------------------------
// Mode (DESIGN §4 + §9.5)
// ---------------------------------------------------------------------------

/// Loop guard mode: `off | shadow | active`.
///
/// Persisted as a setting (see [`resolve_loop_guard_mode`]) and
/// overridable per process with the `BOOM_LOOP_GUARD` env var.
/// Default when nothing is stored: `shadow` — the guard observes
/// and logs, never intervenes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoopGuardMode {
    Off,
    Shadow,
    Active,
}

impl LoopGuardMode {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" => Some(Self::Off),
            "shadow" => Some(Self::Shadow),
            "active" => Some(Self::Active),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Shadow => "shadow",
            Self::Active => "active",
        }
    }

    /// Whether the guard observes at all (both `shadow` and
    /// `active` observe and log; only `active` enforces).
    pub fn is_on(&self) -> bool {
        !matches!(self, Self::Off)
    }

    /// Whether decisions are enforced (P3): NOTE injected,
    /// REFUSE blocks at dispatch, STOP ends the turn. `shadow`
    /// never enforces — it is the graduation candidate's
    /// observation mode, and the shipped default.
    pub fn enforces(&self) -> bool {
        matches!(self, Self::Active)
    }
}

/// Env var that overrides the persisted mode (DESIGN §9.5 —
/// exists so VM test runs can flip the mode without touching the
/// stored setting).
pub const MODE_ENV: &str = "BOOM_LOOP_GUARD";

/// The persisted mode store: `$BOOM_HOME/loop_guard/settings.json`
/// (`{"mode": "shadow"}`), following the small-file settings
/// pattern of `server::plan_gate`. Kept beside `shadow.jsonl` so
/// everything the guard owns lives in one directory.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct ModeFile {
    mode: String,
}

fn settings_path_at(home: &Path) -> PathBuf {
    home.join("loop_guard").join("settings.json")
}

/// Resolve the effective mode for a home directory: env override
/// first (when it parses), then the persisted setting, then the
/// land default `shadow`. An unreadable store or an unparseable
/// value degrades to the default — never to `active`.
pub fn resolve_loop_guard_mode_at(home: &Path, env_value: Option<&str>) -> LoopGuardMode {
    if let Some(raw) = env_value {
        if let Some(mode) = LoopGuardMode::parse(raw) {
            return mode;
        }
    }
    if let Ok(text) = std::fs::read_to_string(settings_path_at(home)) {
        if let Ok(file) = serde_json::from_str::<ModeFile>(&text) {
            if let Some(mode) = LoopGuardMode::parse(&file.mode) {
                return mode;
            }
        }
    }
    LoopGuardMode::Shadow
}

/// Resolve the effective mode for this process (DESIGN §9.5):
/// the wiring layer calls this when building each turn's
/// `HarnessConfig`.
pub fn resolve_loop_guard_mode() -> LoopGuardMode {
    resolve_loop_guard_mode_at(
        &crate::server::state::boom_home_dir(),
        std::env::var(MODE_ENV).ok().as_deref(),
    )
}

/// Persist a mode (the graduation / rollback act of DESIGN §9.5:
/// flipping the stored value, no rebuild). Written atomically —
/// temp file + rename — with owner-only permissions, like the
/// other stores under `$BOOM_HOME`.
pub fn set_persisted_mode_at(home: &Path, mode: LoopGuardMode) -> std::io::Result<()> {
    let dir = home.join("loop_guard");
    std::fs::create_dir_all(&dir)?;
    let body = serde_json::to_string(&ModeFile {
        mode: mode.as_str().to_string(),
    })
    .map_err(std::io::Error::other)?;
    let tmp = dir.join("settings.json.tmp");
    std::fs::write(&tmp, body)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp, settings_path_at(home))
}

// ---------------------------------------------------------------------------
// Prior table (DESIGN §2.1 + §4): the ONLY numbers in this module.
// Every threshold below is a function of the turn's step budget
// (and, from P4, of a learned baseline clamped by these same
// bounds). Each ratio carries its reason; there is deliberately
// no absolute "N times" constant anywhere.
// ---------------------------------------------------------------------------

struct PriorTable {
    /// Floor divisor: a streak shorter than ~1/6 of the step
    /// budget is ordinary retrying, not a loop.
    floor_div: usize,
    /// …but never below 2: a single repetition proves nothing.
    floor_min: usize,
    /// Ceiling divisor: no signal may take longer than half the
    /// step budget to reach the ladder's last rung — past that
    /// the turn is spent anyway.
    ceiling_div: usize,
    /// Unknown-class dead calls get half again the deterministic
    /// allowance (×3/2): the class is partly a guess, so the
    /// guard asks for more evidence before even noting.
    unknown_num: usize,
    unknown_den: usize,
    /// Same-answer divisor: identical results are weaker evidence
    /// than dead errors (a poll may legitimately repeat briefly),
    /// so the soft threshold starts at ~1/4 of the budget.
    same_answer_div: usize,
    /// No-progress divisor: ~1/3 of the budget spent with nothing
    /// new is a loop by any reading; NOTE lands there, STOP at
    /// the ceiling.
    no_progress_div: usize,
}

const PRIORS: PriorTable = PriorTable {
    floor_div: 6,
    floor_min: 2,
    ceiling_div: 2,
    unknown_num: 3,
    unknown_den: 2,
    same_answer_div: 4,
    no_progress_div: 3,
};

fn ceil_div(n: usize, d: usize) -> usize {
    n.div_ceil(d)
}

/// The lowest any threshold may go for this budget.
pub fn floor_threshold(max_turns: usize) -> usize {
    PRIORS.floor_min.max(ceil_div(max_turns, PRIORS.floor_div))
}

/// The highest any threshold may go for this budget.
pub fn ceiling_threshold(max_turns: usize) -> usize {
    floor_threshold(max_turns).max(max_turns / PRIORS.ceiling_div)
}

fn clamped(value: usize, max_turns: usize) -> usize {
    value.clamp(floor_threshold(max_turns), ceiling_threshold(max_turns))
}

/// The soft (NOTE) threshold for a signal at this step budget.
/// `Transient` dead calls have no threshold — they never feed
/// the dead-call signal at all (DESIGN §3: transient failures
/// belong to the provider layer's retry/backoff).
pub fn soft_threshold(signal: Signal, class: ErrorClass, max_turns: usize) -> usize {
    match signal {
        Signal::DeadCall => match class {
            ErrorClass::Deterministic => floor_threshold(max_turns),
            ErrorClass::Unknown => clamped(
                ceil_div(
                    floor_threshold(max_turns) * PRIORS.unknown_num,
                    PRIORS.unknown_den,
                ),
                max_turns,
            ),
            ErrorClass::Transient => usize::MAX,
        },
        Signal::SameAnswer => clamped(ceil_div(max_turns, PRIORS.same_answer_div), max_turns),
        Signal::NoProgress => clamped(ceil_div(max_turns, PRIORS.no_progress_div), max_turns),
    }
}

// ---------------------------------------------------------------------------
// Signals, error classes, decisions
// ---------------------------------------------------------------------------

/// The three loop signals (DESIGN §3, Lớp 1). The string forms
/// are the `<signal>` segment of the `early_exit:loop_guard:<signal>`
/// stop reason (DESIGN §9.3) and of the shadow log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    DeadCall,
    SameAnswer,
    NoProgress,
}

impl Signal {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::DeadCall => "dead_call",
            Self::SameAnswer => "same_answer",
            Self::NoProgress => "no_progress",
        }
    }
}

/// What kind of failure a tool result is (DESIGN §3, Lớp 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorClass {
    /// Retrying the identical call cannot succeed (bad args,
    /// missing tool, policy refusal, not found, parse error).
    Deterministic,
    /// May succeed on retry (timeout, 429, 5xx, network).
    Transient,
    /// Cannot tell — treated gently.
    Unknown,
}

impl ErrorClass {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Deterministic => "deterministic",
            Self::Transient => "transient",
            Self::Unknown => "unknown",
        }
    }
}

/// Where an error classification came from (DESIGN §9.1, in
/// priority order). Recorded in the shadow log so the P3
/// graduation report can weigh how much of the evidence is
/// low-confidence heuristic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorSource {
    /// Labelled by the dispatch/broker layer at the source.
    Dispatch,
    /// Declared by the tool itself in its result.
    ToolHint,
    /// Inferred from the observation text. Never yields
    /// Deterministic (DESIGN §9.1).
    Heuristic,
}

impl ErrorSource {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Dispatch => "dispatch",
            Self::ToolHint => "tool_hint",
            Self::Heuristic => "heuristic",
        }
    }
}

/// One rung of the intervention ladder (DESIGN §3, Lớp 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecisionKind {
    Note,
    Refuse,
    Stop,
}

impl DecisionKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Note => "note",
            Self::Refuse => "refuse",
            Self::Stop => "stop",
        }
    }
}

/// Which surface a turn belongs to, for the stats namespace
/// (DESIGN §9.6). P1 only stamps it on shadow lines; P4 keys
/// learned baselines by `(bot_id, tool, surface)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuardSurface {
    Chat,
    Subagent,
}

impl GuardSurface {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Subagent => "subagent",
        }
    }
}

// ---------------------------------------------------------------------------
// Enforcement surface (P3): verdicts, evaluations, model-facing text
// ---------------------------------------------------------------------------

/// What the dispatch path must do with a call (DESIGN §3, Lớp 2).
/// Computed by [`LoopGuard::check_dispatch`] atomically with the
/// occurrence record. In `shadow` mode the verdict is always
/// `Proceed` — the ladder rungs are logged, never enforced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DispatchVerdict {
    /// Run the call normally.
    Proceed,
    /// The fingerprint was NOTE'd and is being dispatched again:
    /// do NOT run it; the model receives the refusal text as the
    /// call's observation.
    Refuse { signal: Signal },
    /// The fingerprint was REFUSE'd and is being dispatched yet
    /// again: do NOT run it, and end the turn after this batch
    /// with `early_exit:loop_guard:<signal>`.
    Stop { signal: Signal },
}

/// The result of the pre-run check-and-record: the shadow events
/// to log plus the verdict the dispatch path must honour.
pub struct DispatchCheck {
    pub events: Vec<ShadowEvent>,
    pub verdict: DispatchVerdict,
}

/// The result of the post-batch evaluation: the shadow events to
/// log, the NOTE texts to inject into the conversation (active
/// mode only — always empty in `shadow`), and the STOP to enforce
/// after this batch (active mode only — always `None` in
/// `shadow`).
pub struct BatchEvaluation {
    pub events: Vec<ShadowEvent>,
    pub notes: Vec<String>,
    pub stop: Option<Signal>,
}

/// One plain clause naming what a signal saw, shared by the NOTE
/// and refusal texts so the model hears one consistent story.
fn signal_phrase(signal: Signal) -> &'static str {
    match signal {
        Signal::DeadCall => "keeps failing the same unrecoverable way",
        Signal::SameAnswer => "keeps returning the exact same result",
        Signal::NoProgress => "is part of a stretch of steps that produced nothing new",
    }
}

/// The NOTE text injected into the conversation in active mode
/// (DESIGN §3, Lớp 2): the concrete evidence, then the ask —
/// change approach, or say plainly where things are stuck. No
/// argument values are ever quoted (fingerprints only, DESIGN
/// §5); the tool name and the streak are the evidence.
pub fn note_text(signal: Signal, tool: Option<&str>, streak: usize) -> String {
    match signal {
        Signal::DeadCall => format!(
            "[System] Loop warning: the call to '{}' has failed {streak} times with the \
             same kind of error, and retrying it unchanged will keep failing. Do not \
             repeat the identical call — change the arguments or the approach, or tell \
             the user plainly where you are stuck.",
            tool.unwrap_or("the tool"),
        ),
        Signal::SameAnswer => format!(
            "[System] Loop warning: the call to '{}' has returned the exact same result \
             {streak} times in a row. Repeating it will not produce anything new — try \
             a different call or a different approach, or finish with what you already \
             have.",
            tool.unwrap_or("the tool"),
        ),
        Signal::NoProgress => format!(
            "[System] Loop warning: the last {streak} steps produced nothing new. \
             Change strategy — a different tool, different arguments, or a different \
             breakdown of the task — or tell the user plainly where you are stuck."
        ),
    }
}

/// The observation a blocked call returns in active mode: why it
/// did not run, and what happens if the model insists. Shaped
/// like the dispatch layer's other refusals (`Error: …`) so the
/// model reads it as the call's outcome.
pub fn refusal_text(signal: Signal, tool: &str, stop: bool) -> String {
    if stop {
        format!(
            "Error: the anti-loop guard refused to run this call and is ending the \
             turn: '{tool}' {} — it was repeated unchanged after a warning and a \
             refusal. The call did not run.",
            signal_phrase(signal),
        )
    } else {
        format!(
            "Error: the anti-loop guard refused to run this call: '{tool}' {} — it \
             was already warned about and has been repeated unchanged. The call did \
             not run. Change the arguments or use a different approach; repeating \
             the identical call again will end the turn.",
            signal_phrase(signal),
        )
    }
}

// ---------------------------------------------------------------------------
// Error classification (DESIGN §9.1)
// ---------------------------------------------------------------------------

/// Classify an error observation. `dispatch` is the label the
/// dispatch layer attached at the source (malformed args, unknown
/// tool, policy refusal — all Deterministic); it always wins.
/// Next, a tool-declared hint: a JSON result carrying
/// `"error_kind": "deterministic" | "transient"`. Last, the text
/// heuristic — which by design can only return Transient or
/// Unknown, never Deterministic.
pub fn classify_error(
    observation: &str,
    dispatch: Option<ErrorClass>,
) -> (ErrorClass, ErrorSource) {
    if let Some(class) = dispatch {
        return (class, ErrorSource::Dispatch);
    }
    if let Ok(value) = serde_json::from_str::<Value>(observation.trim()) {
        if let Some(kind) = value.get("error_kind").and_then(Value::as_str) {
            match kind {
                "deterministic" => return (ErrorClass::Deterministic, ErrorSource::ToolHint),
                "transient" => return (ErrorClass::Transient, ErrorSource::ToolHint),
                _ => {}
            }
        }
    }
    let lower = observation.to_lowercase();
    const TRANSIENT_MARKERS: &[&str] = &[
        "timeout",
        "timed out",
        "429",
        "too many requests",
        "rate limit",
        "rate_limit",
        "500 internal",
        "502",
        "503",
        "504",
        "bad gateway",
        "service unavailable",
        "temporarily unavailable",
        "connection reset",
        "connection refused",
        "network error",
        "overloaded",
    ];
    if TRANSIENT_MARKERS.iter().any(|m| lower.contains(m)) {
        (ErrorClass::Transient, ErrorSource::Heuristic)
    } else {
        (ErrorClass::Unknown, ErrorSource::Heuristic)
    }
}

// ---------------------------------------------------------------------------
// Fingerprints
// ---------------------------------------------------------------------------

/// One-way digest used for every fingerprint. Deterministic
/// across runs (`DefaultHasher::new` has fixed keys), so shadow
/// lines from different turns stay comparable.
pub(crate) fn digest(text: &str) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

fn fp_hex(fp: u64) -> String {
    format!("{fp:016x}")
}

/// Canonical form of call arguments: object keys sorted
/// recursively, so the same call serialized with a different key
/// order fingerprints identically (the MausBot lesson, DESIGN §3).
pub fn canonical_args(args: &Value) -> Value {
    match args {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut out = Map::with_capacity(map.len());
            for key in keys {
                out.insert(key.clone(), canonical_args(&map[key]));
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(canonical_args).collect()),
        other => other.clone(),
    }
}

/// Fingerprint of one call: tool name + canonical args, with
/// known secrets masked BEFORE hashing (DESIGN §5): the shield
/// replaces every tracked credential value in the serialized
/// args with its class marker, so the digest input never carries
/// a raw secret — and two calls that differ only in which
/// credential they carry fingerprint the same, which is the
/// safe direction. Only the digest is ever stored or logged;
/// args themselves are kept nowhere.
pub fn call_fingerprint(tool: &str, args: &Value, shield: &SecretShield) -> u64 {
    let canonical = canonical_args(args);
    let serialized = serde_json::to_string(&canonical).unwrap_or_default();
    let (masked, _hits) = shield.redact(&serialized);
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    tool.hash(&mut hasher);
    0u8.hash(&mut hasher);
    masked.hash(&mut hasher);
    hasher.finish()
}

/// Result fingerprint after reduction (DESIGN §3): volatile
/// bookkeeping fields are dropped from structured results, and
/// image payloads are removed entirely — a result carrying an
/// image is NEVER "the same answer" (`fp: None` marks it
/// always-novel), because two screenshots are different evidence
/// even when their metadata matches (the MausBot lesson).
pub struct ResultPrint {
    pub fp: Option<u64>,
    pub has_image: bool,
}

/// JSON keys whose values change without meaning anything (a
/// clock reading, a request id, a duration). Deliberately small:
/// dropping a meaningful field would merge genuinely different
/// results into a false "same answer".
const VOLATILE_KEYS: &[&str] = &[
    "timestamp",
    "request_id",
    "elapsed_ms",
    "duration_ms",
    "took_ms",
];

fn reduce_result(value: &mut Value, has_image: &mut bool) {
    match value {
        Value::Object(map) => {
            map.retain(|k, _| !VOLATILE_KEYS.contains(&k.as_str()));
            if map.remove("image_base64").is_some() {
                *has_image = true;
            }
            for (_, v) in map.iter_mut() {
                reduce_result(v, has_image);
            }
        }
        Value::Array(items) => {
            for item in items.iter_mut() {
                reduce_result(item, has_image);
            }
        }
        _ => {}
    }
}

pub fn result_fingerprint(observation: &str) -> ResultPrint {
    let trimmed = observation.trim();
    if let Ok(mut value) = serde_json::from_str::<Value>(trimmed) {
        let mut has_image = false;
        reduce_result(&mut value, &mut has_image);
        if has_image {
            return ResultPrint {
                fp: None,
                has_image: true,
            };
        }
        let reduced = serde_json::to_string(&value).unwrap_or_else(|_| trimmed.to_string());
        return ResultPrint {
            fp: Some(digest(&reduced)),
            has_image: false,
        };
    }
    ResultPrint {
        fp: Some(digest(trimmed)),
        has_image: false,
    }
}

// ---------------------------------------------------------------------------
// Shadow log (DESIGN §Lớp 4.1)
// ---------------------------------------------------------------------------

/// One shadow-log line. Only fingerprints, names and counters —
/// never argument values, never observation content (DESIGN §5:
/// the log must not become a secret leak with a friendlier name).
#[derive(Debug, Clone, Serialize)]
pub struct ShadowEvent {
    pub ts: i64,
    /// `note` | `refuse` | `stop` | `turn_end`.
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signal: Option<String>,
    pub bot_id: String,
    pub surface: String,
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub call_fp: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result_fp: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub streak: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub threshold: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_class: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_source: Option<String>,
    /// `turn_end` lines only: how the turn actually ended (the
    /// old controller's reason included) — the raw material for
    /// the false-block estimate in the graduation report.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop_reason: Option<String>,
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn shadow_path_at(home: &Path) -> PathBuf {
    home.join("loop_guard").join("shadow.jsonl")
}

/// Serializes appends inside the one process: dispatch is
/// parallel, and two events written concurrently must not
/// interleave mid-line.
fn shadow_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

/// Append shadow events under `home`. Best-effort like the usage
/// ledger: a failed write is reported on stderr and never fails
/// the turn the guard was observing.
pub fn emit_shadow_events_at(home: &Path, events: &[ShadowEvent]) {
    if events.is_empty() {
        return;
    }
    let mut body = String::new();
    for event in events {
        match serde_json::to_string(event) {
            Ok(line) => {
                body.push_str(&line);
                body.push('\n');
            }
            Err(_) => return,
        }
    }
    let _guard = shadow_lock().lock().unwrap_or_else(|p| p.into_inner());
    let path = shadow_path_at(home);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    match options.open(&path) {
        Ok(mut f) => {
            if let Err(e) = f.write_all(body.as_bytes()) {
                eprintln!("[boom-core] loop guard shadow write failed: {e}");
            }
        }
        Err(e) => eprintln!("[boom-core] loop guard shadow open failed: {e}"),
    }
}

/// Append shadow events to this process's `$BOOM_HOME`.
pub fn emit_shadow_events(events: &[ShadowEvent]) {
    emit_shadow_events_at(&crate::server::state::boom_home_dir(), events);
}

// ---------------------------------------------------------------------------
// The guard state machine (one instance per turn)
// ---------------------------------------------------------------------------

#[derive(Default)]
struct CallState {
    tool: String,
    /// Dispatches of this fingerprint so far this turn.
    occurrences: usize,
    /// Deterministic failures of this fingerprint, counted
    /// across the whole turn (not just consecutively — DESIGN §3).
    dead_count: usize,
    /// Classification source of the most recent Deterministic
    /// failure counted in `dead_count`.
    dead_source: Option<ErrorSource>,
    /// Run length of identical successful results (1 = first
    /// sighting of the current result).
    same_answer_streak: usize,
    last_result_fp: Option<u64>,
    last_error_class: Option<ErrorClass>,
    last_error_source: Option<ErrorSource>,
    /// Ladder state (DESIGN §9.4): which signal NOTE'd this
    /// fingerprint, and whether the REFUSE / STOP rungs have
    /// already been logged for it.
    noted_signal: Option<Signal>,
    refused: bool,
    stop_logged: bool,
}

struct PendingCall {
    fp: u64,
    dispatch_error: Option<ErrorClass>,
}

/// Per-turn loop guard. All methods are synchronous and cheap;
/// the owning `Shared` wraps the guard in a `Mutex` and never
/// holds the lock across an await (DESIGN §9.2).
pub struct LoopGuard {
    mode: LoopGuardMode,
    max_turns: usize,
    session_id: String,
    surface: GuardSurface,
    calls: HashMap<u64, CallState>,
    pending: HashMap<String, PendingCall>,
    seen_results: HashSet<u64>,
    no_progress_streak: usize,
    np_noted: bool,
    np_stop_logged: bool,
    /// A STOP rung reached at dispatch time (active mode only):
    /// the batch is already in flight, so the verdict refuses the
    /// call and parks the signal here for the loop to enforce at
    /// the post-batch evaluation point.
    pending_stop: Option<Signal>,
    events_emitted: usize,
}

impl LoopGuard {
    pub fn new(
        mode: LoopGuardMode,
        max_turns: usize,
        session_id: &str,
        surface: GuardSurface,
    ) -> Self {
        Self {
            mode,
            max_turns,
            session_id: session_id.to_string(),
            surface,
            calls: HashMap::new(),
            pending: HashMap::new(),
            seen_results: HashSet::new(),
            no_progress_streak: 0,
            np_noted: false,
            np_stop_logged: false,
            pending_stop: None,
            events_emitted: 0,
        }
    }

    pub fn mode(&self) -> LoopGuardMode {
        self.mode
    }

    /// Subagent child loops are constructed before their depth is
    /// applied (DESIGN §9.6: subagent turns run the guard, under
    /// their own surface).
    pub fn set_surface(&mut self, surface: GuardSurface) {
        self.surface = surface;
    }

    /// Forget this turn's evidence; the loop reuses the guard for
    /// a fresh prompt (mirrors `TurnController::reset`).
    pub fn reset(&mut self, max_turns: usize) {
        self.max_turns = max_turns;
        self.calls.clear();
        self.pending.clear();
        self.seen_results.clear();
        self.no_progress_streak = 0;
        self.np_noted = false;
        self.np_stop_logged = false;
        self.pending_stop = None;
        self.events_emitted = 0;
    }

    fn event(
        &mut self,
        bot_id: &str,
        kind: DecisionKind,
        signal: Signal,
        tool: Option<&str>,
        call_fp: Option<u64>,
        result_fp: Option<u64>,
        streak: Option<usize>,
        threshold: Option<usize>,
        error: Option<(ErrorClass, ErrorSource)>,
    ) -> ShadowEvent {
        self.events_emitted += 1;
        ShadowEvent {
            ts: now_unix(),
            kind: kind.as_str().to_string(),
            signal: Some(signal.as_str().to_string()),
            bot_id: bot_id.to_string(),
            surface: self.surface.as_str().to_string(),
            session_id: self.session_id.clone(),
            tool: tool.map(str::to_string),
            call_fp: call_fp.map(fp_hex),
            result_fp: result_fp.map(fp_hex),
            streak,
            threshold,
            error_class: error.map(|(c, _)| c.as_str().to_string()),
            error_source: error.map(|(_, s)| s.as_str().to_string()),
            stop_reason: None,
        }
    }

    /// Pre-run check-and-record (DESIGN §9.2), called on the
    /// dispatch path before the call executes: the fingerprint's
    /// occurrence is recorded atomically with the ladder check,
    /// so a duplicate inside the SAME parallel batch already
    /// counts as a repetition. Returns the shadow events for the
    /// REFUSE / STOP rungs when a previously NOTE'd fingerprint
    /// is dispatched again, plus the verdict (P3): in `shadow`
    /// mode the verdict is always `Proceed` (the rungs are
    /// logged, never enforced); in `active` mode a REFUSE rung
    /// blocks the call, and a STOP rung blocks it and parks the
    /// signal in `pending_stop` for the loop to enforce after
    /// the batch. A blocked call gets no pending entry — it
    /// never runs, so there is no result to record against it.
    pub fn check_dispatch(
        &mut self,
        bot_id: &str,
        call_id: &str,
        tool: &str,
        args: &Value,
        shield: &SecretShield,
    ) -> DispatchCheck {
        if !self.mode.is_on() {
            return DispatchCheck {
                events: Vec::new(),
                verdict: DispatchVerdict::Proceed,
            };
        }
        let fp = call_fingerprint(tool, args, shield);
        // Decide the ladder rung (if any) inside the borrow, then
        // build the event after it ends.
        let mut ladder: Option<(
            DecisionKind,
            Signal,
            usize,
            Option<(ErrorClass, ErrorSource)>,
        )> = None;
        {
            let state = self.calls.entry(fp).or_insert_with(|| CallState {
                tool: tool.to_string(),
                ..CallState::default()
            });
            state.occurrences += 1;
            if let Some(signal) = state.noted_signal {
                let error = match (state.last_error_class, state.last_error_source) {
                    (Some(c), Some(s)) => Some((c, s)),
                    _ => None,
                };
                if !state.refused {
                    state.refused = true;
                    ladder = Some((DecisionKind::Refuse, signal, state.occurrences, error));
                } else if !state.stop_logged {
                    state.stop_logged = true;
                    ladder = Some((DecisionKind::Stop, signal, state.occurrences, error));
                }
            }
        }
        let verdict = match (self.mode.enforces(), ladder) {
            (true, Some((DecisionKind::Refuse, signal, _, _))) => {
                DispatchVerdict::Refuse { signal }
            }
            (true, Some((DecisionKind::Stop, signal, _, _))) => DispatchVerdict::Stop { signal },
            _ => DispatchVerdict::Proceed,
        };
        if let DispatchVerdict::Stop { signal } = verdict {
            self.pending_stop = Some(signal);
        }
        if matches!(verdict, DispatchVerdict::Proceed) {
            self.pending
                .entry(call_id.to_string())
                .or_insert(PendingCall {
                    fp,
                    dispatch_error: None,
                });
        }
        let mut events = Vec::new();
        if let Some((kind, signal, occurrences, error)) = ladder {
            events.push(self.event(
                bot_id,
                kind,
                signal,
                Some(tool),
                Some(fp),
                None,
                Some(occurrences),
                None,
                error,
            ));
        }
        DispatchCheck { events, verdict }
    }

    /// Attach the dispatch layer's own error label at the source
    /// (DESIGN §9.1, source 1): malformed args, unknown tool and
    /// policy refusals are Deterministic, and the label is
    /// recorded here — where the refusal is produced — rather
    /// than guessed later from the observation text.
    pub fn mark_dispatch_error(&mut self, call_id: &str, class: ErrorClass) {
        if let Some(pending) = self.pending.get_mut(call_id) {
            pending.dispatch_error = Some(class);
        }
    }

    /// Record one finished call's result: updates the result
    /// fingerprints, the progress bit and the per-call streaks.
    /// Decisions are NOT taken here — NOTE / STOP-by-streak are
    /// evaluated after the batch at [`Self::evaluate_after_batch`],
    /// the same point where the old controller is consulted
    /// (DESIGN §7, P1).
    pub fn record_result(&mut self, call_id: &str, observation: &str, is_error: bool) {
        if !self.mode.is_on() {
            return;
        }
        let Some(pending) = self.pending.remove(call_id) else {
            return;
        };
        let fp = pending.fp;
        let print = result_fingerprint(observation);

        // Progress bit (DESIGN §3 + §9.7 — P1 sources only): the
        // result is new TO THIS TURN, or carries an image (always
        // new evidence). Novelty is judged at turn level, not per
        // call: a loop that varies its args slightly each time
        // while the world keeps answering the same thing is
        // exactly the "different args, going nowhere" case §3
        // promises to catch, and it only shows up turn-wide.
        // (The per-call reading of §3's fourth source is subsumed:
        // a result that differs meaningfully from this call's
        // earlier results has a different reduced fingerprint, so
        // it is turn-novel unless another call already produced
        // it — in which case it brought the turn nothing new.)
        // A blank observation is never progress, however novel.
        let blank = observation.trim().is_empty();
        let novel_turn = print
            .fp
            .map(|f| !self.seen_results.contains(&f))
            .unwrap_or(false);
        let progress = !blank && (print.has_image || novel_turn);
        if let Some(f) = print.fp {
            self.seen_results.insert(f);
        }
        if progress {
            self.no_progress_streak = 0;
        } else {
            self.no_progress_streak += 1;
        }

        let state = self.calls.entry(fp).or_default();
        if is_error {
            let (class, source) = classify_error(observation, pending.dispatch_error);
            state.last_error_class = Some(class);
            state.last_error_source = Some(source);
            if class == ErrorClass::Deterministic {
                state.dead_count += 1;
                state.dead_source = Some(source);
            }
            // A failure breaks any run of identical answers.
            state.same_answer_streak = 0;
            state.last_result_fp = None;
        } else {
            match print.fp {
                Some(f) => {
                    if state.last_result_fp == Some(f) {
                        state.same_answer_streak += 1;
                    } else {
                        state.same_answer_streak = 1;
                        state.last_result_fp = Some(f);
                    }
                }
                None => {
                    // Image-bearing: never the same answer.
                    state.same_answer_streak = 0;
                    state.last_result_fp = None;
                }
            }
        }
    }

    /// Post-batch evaluation (DESIGN §7): streaks that crossed
    /// their soft threshold become NOTE decisions; a no-progress
    /// streak at the ceiling becomes a STOP decision. In `active`
    /// mode the evaluation also carries the NOTE texts for the
    /// loop to inject and the STOP to enforce — a STOP parked by
    /// a dispatch-time verdict ([`Self::check_dispatch`]) first,
    /// else the no-progress ceiling reached by this batch. In
    /// `shadow` mode both stay empty: decisions are logged, the
    /// turn is never touched. `extra_progress` carries the one
    /// progress source dispatch cannot see — the turn's named
    /// deliverable changed content in this batch (DESIGN §9.7).
    pub fn evaluate_after_batch(&mut self, bot_id: &str, extra_progress: bool) -> BatchEvaluation {
        if !self.mode.is_on() {
            return BatchEvaluation {
                events: Vec::new(),
                notes: Vec::new(),
                stop: None,
            };
        }
        if extra_progress {
            self.no_progress_streak = 0;
        }
        // First pass: decide (immutable reads only).
        let mut notes: Vec<(
            u64,
            Signal,
            usize,
            usize,
            Option<u64>,
            Option<(ErrorClass, ErrorSource)>,
        )> = Vec::new();
        for (fp, state) in &self.calls {
            if state.noted_signal.is_some() {
                continue;
            }
            if state.dead_count > 0 {
                let threshold =
                    soft_threshold(Signal::DeadCall, ErrorClass::Deterministic, self.max_turns);
                if state.dead_count >= threshold {
                    notes.push((
                        *fp,
                        Signal::DeadCall,
                        state.dead_count,
                        threshold,
                        None,
                        state.dead_source.map(|s| (ErrorClass::Deterministic, s)),
                    ));
                    continue;
                }
            }
            let threshold = soft_threshold(Signal::SameAnswer, ErrorClass::Unknown, self.max_turns);
            if state.same_answer_streak >= threshold {
                notes.push((
                    *fp,
                    Signal::SameAnswer,
                    state.same_answer_streak,
                    threshold,
                    state.last_result_fp,
                    None,
                ));
            }
        }
        let np_soft = soft_threshold(Signal::NoProgress, ErrorClass::Unknown, self.max_turns);
        let np_ceiling = ceiling_threshold(self.max_turns);
        let np_note = !self.np_noted && self.no_progress_streak >= np_soft;
        let np_stop = !self.np_stop_logged && self.no_progress_streak >= np_ceiling;

        // Second pass: apply ladder state + build events. In
        // active mode each NOTE also yields the text the loop
        // injects into the conversation (P3); in shadow mode the
        // decisions are only ever logged.
        let mut events = Vec::new();
        let mut note_texts: Vec<String> = Vec::new();
        for (fp, signal, streak, threshold, result_fp, error) in notes {
            let tool = if let Some(state) = self.calls.get_mut(&fp) {
                state.noted_signal = Some(signal);
                state.tool.clone()
            } else {
                continue;
            };
            if self.mode.enforces() {
                note_texts.push(note_text(signal, Some(&tool), streak));
            }
            events.push(self.event(
                bot_id,
                DecisionKind::Note,
                signal,
                Some(&tool),
                Some(fp),
                result_fp,
                Some(streak),
                Some(threshold),
                error,
            ));
        }
        if np_note {
            self.np_noted = true;
            if self.mode.enforces() {
                note_texts.push(note_text(Signal::NoProgress, None, self.no_progress_streak));
            }
            events.push(self.event(
                bot_id,
                DecisionKind::Note,
                Signal::NoProgress,
                None,
                None,
                None,
                Some(self.no_progress_streak),
                Some(np_soft),
                None,
            ));
        }
        if np_stop {
            self.np_stop_logged = true;
            events.push(self.event(
                bot_id,
                DecisionKind::Stop,
                Signal::NoProgress,
                None,
                None,
                None,
                Some(self.no_progress_streak),
                Some(np_ceiling),
                None,
            ));
        }
        // The STOP to enforce (active mode only): a dispatch-time
        // STOP parked by `check_dispatch` happened first, so it
        // wins; the no-progress ceiling reached by this batch is
        // the fallback. Shadow mode never surfaces either.
        let stop = if self.mode.enforces() {
            self.pending_stop.take().or(if np_stop {
                Some(Signal::NoProgress)
            } else {
                None
            })
        } else {
            None
        };
        BatchEvaluation {
            events,
            notes: note_texts,
            stop,
        }
    }

    /// End-of-turn reconciliation line (DESIGN §Lớp 4.1): emitted
    /// only when the guard produced at least one decision this
    /// turn, carrying how the turn ACTUALLY ended — a turn that
    /// went on to complete marks its decisions as possible false
    /// blocks; a turn the old controller or the budget killed
    /// marks them as catches. Silent turns log nothing.
    pub fn finish_turn(&mut self, bot_id: &str, stop_reason: &str) -> Vec<ShadowEvent> {
        if !self.mode.is_on() || self.events_emitted == 0 {
            return Vec::new();
        }
        self.events_emitted += 1;
        vec![ShadowEvent {
            ts: now_unix(),
            kind: "turn_end".to_string(),
            signal: None,
            bot_id: bot_id.to_string(),
            surface: self.surface.as_str().to_string(),
            session_id: self.session_id.clone(),
            tool: None,
            call_fp: None,
            result_fp: None,
            streak: None,
            threshold: None,
            error_class: None,
            error_source: None,
            stop_reason: Some(stop_reason.to_string()),
        }]
    }
}

#[cfg(test)]
#[path = "loop_guard_tests.rs"]
mod tests;
