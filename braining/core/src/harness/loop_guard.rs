//! Anti-loop guard for the ReAct loop ("repeat guard"):
//! per-call, cross-step loop detection, shadow logging, and —
//! behind the `active` mode — enforcement.
//!
//! The original [`super::react::TurnController`] only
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
//!   not seen. The progress sources are: a result
//!   fingerprint novel to the whole turn (novelty judged turn-wide,
//!   so varying the args while the answers stay the same is still
//!   no progress), an image-bearing result, or the turn's named
//!   deliverable changing content;
//! - errors are classified Deterministic / Transient / Unknown
//!   from three prioritised sources: a label the
//!   dispatch layer attaches at the source, a hint the tool itself
//!   declares, or — last and least trusted — a text heuristic
//!   that can only ever yield Transient or Unknown, so a
//!   heuristic-only error can never on its own justify a STOP;
//! - three signals are tracked across the whole turn: dead-call
//!   (the same call failing Deterministic again and again),
//!   same-answer (the same call returning the identical result),
//!   no-progress (consecutive results with no progress bit
//!   anywhere — the signal that catches alternating loops);
//! - intervention is a ladder: NOTE when a streak
//!   crosses its soft threshold, REFUSE when the noted fingerprint
//!   is dispatched again, STOP when it is dispatched yet again.
//!   Thresholds are *functions* of the turn's step budget plus —
//!   a learned per-(bot, tool) baseline; the only
//!   constants are the prior ratios and the safety floor/ceiling
//!   in [`PRIORS`], each with its reason stated.
//!
//! SCOPE (honest): the guard DETECTS and LOGS in every mode —
//! every NOTE / REFUSE / STOP decision is appended to
//! `$DIAS_HOME/loop_guard/shadow.jsonl`. In `shadow` mode — the
//! default, and the mode this code ships with — nothing is
//! blocked and the old `TurnController` still holds stopping
//! authority. Enforcement lives behind `active` only: a NOTE
//! is injected into the conversation as a system note, a REFUSE
//! blocks the repeated call at dispatch (it never runs; the
//! model gets the refusal as the call's observation), and a STOP
//! ends the turn through the existing truthful-abort path with
//! `early_exit:loop_guard:<signal>`. Flipping the persisted
//! default from `shadow` to `active` is a settings change, not
//! a code change, and it has NOT been made — the shadow log is
//! the evidence base for that decision.
//!
//! The LEARNING layer: when a store home
//! is attached (the wiring layer attaches `$DIAS_HOME`; tests and
//! the battery attach a scratch home or none), each clearly-ended
//! turn leaves a per-(bot, tool, surface) sample — the longest
//! retry episode that tool needed before producing something new
//! again — and the pair's baseline is eased toward it by EWMA
//! (one bounded step per turn, audited in `adjustments.jsonl`).
//! Thresholds then read the baseline through the same budget
//! floor/ceiling clamp as the priors, so learning can tighten or
//! loosen a threshold but never past the budget's own bounds;
//! deleting `stats.json` returns every threshold to its prior.
//! One rule in that layer: an error result counts as progress
//! only when its error CLASS is
//! new to the turn — six dead reads of six different missing
//! files are one piece of information ("this class of call
//! fails"), not six, so the no-progress streak now sees that
//! family (see `record_result`).
//!
//! State lives per turn in `Shared` behind a `Mutex`:
//! dispatch is parallel (JoinSet) and cannot reach the
//! `ReActLoop`, so the pre-run check-and-record happens here,
//! atomically under the lock, on the shared dispatch path every
//! surface (chat, subagent, council worker) flows through.

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::security::SecretShield;

// ---------------------------------------------------------------------------
// Mode
// ---------------------------------------------------------------------------

/// Loop guard mode: `off | shadow | active`.
///
/// Persisted as a setting (see [`resolve_loop_guard_mode`]) and
/// overridable per process with the `DIAS_LOOP_GUARD` env var.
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

    /// Whether decisions are enforced: NOTE injected,
    /// REFUSE blocks at dispatch, STOP ends the turn. `shadow`
    /// never enforces — it is the graduation candidate's
    /// observation mode, and the shipped default.
    pub fn enforces(&self) -> bool {
        matches!(self, Self::Active)
    }
}

/// Env var that overrides the persisted mode — exists so test
/// runs can flip the mode without touching the stored setting.
pub const MODE_ENV: &str = "DIAS_LOOP_GUARD";

/// The persisted mode store: `$DIAS_HOME/loop_guard/settings.json`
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

/// Resolve the effective mode for this process:
/// the wiring layer calls this when building each turn's
/// `HarnessConfig`.
pub fn resolve_loop_guard_mode() -> LoopGuardMode {
    resolve_loop_guard_mode_at(
        &crate::server::state::dias_home_dir(),
        std::env::var(MODE_ENV).ok().as_deref(),
    )
}

/// Persist a mode (the graduation / rollback act: flipping
/// the stored value, no rebuild). Written atomically —
/// temp file + rename — with owner-only permissions, like the
/// other stores under `$DIAS_HOME`.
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
// Prior table: the ONLY numbers in this module.
// Every threshold below is a function of the turn's step budget
// (and of a learned baseline clamped by these same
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
/// the dead-call signal at all (transient failures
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

/// The three loop signals. The string forms are the `<signal>`
/// segment of the `early_exit:loop_guard:<signal>` stop reason
/// and of the shadow log.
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

/// What kind of failure a tool result is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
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

/// Where an error classification came from, in priority
/// order. Recorded in the shadow log so the graduation
/// evidence shows how much of it is low-confidence heuristic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorSource {
    /// Labelled by the dispatch/broker layer at the source.
    Dispatch,
    /// Declared by the tool itself in its result.
    ToolHint,
    /// Inferred from the observation text. Never yields
    /// Deterministic.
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

/// One rung of the intervention ladder.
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

/// Which surface a turn belongs to, for the stats namespace:
/// stamped on shadow lines, and the key for learned baselines
/// by `(bot_id, tool, surface)`.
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
// Enforcement surface: verdicts, evaluations, model-facing text
// ---------------------------------------------------------------------------

/// What the dispatch path must do with a call.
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

/// The NOTE text injected into the conversation in active mode:
/// the concrete evidence, then the ask — change approach, or
/// say plainly where things are stuck. No argument values are
/// ever quoted (fingerprints only); the tool name and the
/// streak are the evidence.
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
// Error classification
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
/// order fingerprints identically.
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
/// known secrets masked BEFORE hashing: the shield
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

/// Result fingerprint after reduction: volatile
/// bookkeeping fields are dropped from structured results, and
/// image payloads are removed entirely — a result carrying an
/// image is NEVER "the same answer" (`fp: None` marks it
/// always-novel), because two screenshots are different evidence
/// even when their metadata matches.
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
// In-flight dedupe (parallel-chat §2.6)
//
// The per-turn guard above cannot see sibling turns. When two
// parallel turns of the SAME bot dispatch a call with the same
// (tool, args) fingerprint while the first is still running, the
// second must not execute it twice: a read waits and shares the
// leader's result; a write is refused with a note naming the
// in-flight duplicate. Calls from the SAME turn (owner token
// equal) are untouched — a turn's own parallel batch keeps its
// historical behaviour, the guard ladder judges repetitions.
// ---------------------------------------------------------------------------

/// Whether a tool call mutates state for dedupe purposes: the
/// file writers, shell/process control, the state-changing
/// browser tools, and the outbound-send family shapes the broker
/// also treats as consequential. Everything else is a read whose
/// result can be shared.
pub fn tool_is_write(tool: &str) -> bool {
    matches!(
        tool,
        "file_write"
            | "file_edit"
            | "file_append"
            | "file_delete"
            | "file_copy"
            | "file_move"
            | "shell_run"
            | "shell_bg"
            | "process_kill"
            | "browser_open"
            | "browser_click"
            | "browser_type"
            | "browser_dialog"
            | "browser_upload"
            | "browser_scroll"
            | "browser_close_tab"
            | "browser_close"
            | "browser_fill_saved_login"
    ) || tool.ends_with("_send")
        || tool.contains("_send_")
        || tool.ends_with("_post")
        || tool.ends_with("_publish")
        || tool.ends_with("_delete")
}

/// One in-flight call's shared result slot: the leader publishes
/// exactly once (`Some` = the call's (output, is_error); `None` =
/// the leader went away without finishing, so waiters must retry
/// as a fresh call instead of hanging).
pub struct InflightSlot {
    state: std::sync::Mutex<Option<Option<(String, bool)>>>,
    notify: tokio::sync::Notify,
}

impl InflightSlot {
    fn new() -> Self {
        Self {
            state: std::sync::Mutex::new(None),
            notify: tokio::sync::Notify::new(),
        }
    }

    fn finish(&self, result: Option<(String, bool)>) {
        {
            let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            if state.is_none() {
                *state = Some(result);
            }
        }
        self.notify.notify_waiters();
    }

    /// Wait for the leader to publish. `Some` = shared result;
    /// `None` = the leader vanished — the caller should retry
    /// the dispatch as its own call.
    pub async fn wait(&self) -> Option<(String, bool)> {
        loop {
            if let Some(done) = self
                .state
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone()
            {
                return done;
            }
            let notified = self.notify.notified();
            tokio::pin!(notified);
            // Register for the wakeup BEFORE re-checking, so a
            // finish landing between the check and the await is
            // not missed.
            if notified.as_mut().enable() {
                if let Some(done) = self
                    .state
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .clone()
                {
                    return done;
                }
            }
            notified.await;
        }
    }
}

type InflightKey = (String, String, u64);

struct InflightEntry {
    owner: String,
    slot: Arc<InflightSlot>,
}

/// Process-wide in-flight registry, keyed by
/// `(bot_id, tool, args fingerprint)`.
pub struct InflightRegistry {
    map: std::sync::Mutex<HashMap<InflightKey, InflightEntry>>,
}

/// What [`InflightRegistry::begin`] decided for one dispatch.
pub enum InflightBegin {
    /// No identical call in flight (or only this turn's own):
    /// execute normally. A `Leader` must be completed with the
    /// result so waiting sibling turns can share it.
    Leader(InflightLeader),
    /// This turn already has this exact call in flight: execute
    /// without registering (intra-turn behaviour is unchanged).
    OwnCall,
    /// A sibling turn's identical READ is in flight: wait on the
    /// slot and use its result.
    Wait(Arc<InflightSlot>),
    /// A sibling turn's identical WRITE is in flight: do not run
    /// it a second time.
    DuplicateWrite,
}

/// RAII handle for the registered leader call. `complete`
/// publishes the result to waiters; dropping without completing
/// releases waiters with `None` (they retry as fresh calls) and
/// always removes the registry entry.
pub struct InflightLeader {
    registry: Arc<InflightRegistry>,
    key: InflightKey,
    slot: Arc<InflightSlot>,
    completed: bool,
}

impl InflightLeader {
    pub fn complete(mut self, result: (String, bool)) {
        self.slot.finish(Some(result));
        self.registry.remove(&self.key, &self.slot);
        self.completed = true;
    }
}

impl Drop for InflightLeader {
    fn drop(&mut self) {
        if !self.completed {
            self.slot.finish(None);
            self.registry.remove(&self.key, &self.slot);
        }
    }
}

impl InflightRegistry {
    pub fn new() -> Self {
        Self {
            map: std::sync::Mutex::new(HashMap::new()),
        }
    }

    fn remove(&self, key: &InflightKey, slot: &Arc<InflightSlot>) {
        let mut map = self.map.lock().unwrap_or_else(|p| p.into_inner());
        if map
            .get(key)
            .is_some_and(|e| Arc::ptr_eq(&e.slot, slot))
        {
            map.remove(key);
        }
    }

    /// Register a dispatch from turn `owner` of `bot_id`, or join
    /// / refuse it against a sibling turn's identical in-flight
    /// call (see the section doc).
    pub fn begin(
        self: &Arc<Self>,
        bot_id: &str,
        owner: &str,
        tool: &str,
        args: &Value,
        shield: &SecretShield,
    ) -> InflightBegin {
        let key: InflightKey = (
            bot_id.to_string(),
            tool.to_string(),
            call_fingerprint(tool, args, shield),
        );
        let mut map = self.map.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(entry) = map.get(&key) {
            if entry.owner == owner {
                return InflightBegin::OwnCall;
            }
            if tool_is_write(tool) {
                return InflightBegin::DuplicateWrite;
            }
            return InflightBegin::Wait(entry.slot.clone());
        }
        let slot = Arc::new(InflightSlot::new());
        map.insert(
            key.clone(),
            InflightEntry {
                owner: owner.to_string(),
                slot: slot.clone(),
            },
        );
        InflightBegin::Leader(InflightLeader {
            registry: self.clone(),
            key,
            slot,
            completed: false,
        })
    }

    /// How many calls are currently registered (tests / probes).
    pub fn in_flight_count(&self) -> usize {
        self.map.lock().unwrap_or_else(|p| p.into_inner()).len()
    }
}

/// The process-wide registry the dispatch path dedupes through.
pub fn inflight_registry() -> Arc<InflightRegistry> {
    static REGISTRY: OnceLock<Arc<InflightRegistry>> = OnceLock::new();
    REGISTRY
        .get_or_init(|| Arc::new(InflightRegistry::new()))
        .clone()
}

// ---------------------------------------------------------------------------
// Shadow log
// ---------------------------------------------------------------------------

/// One shadow-log line. Only fingerprints, names and counters —
/// never argument values, never observation content (the log
/// must not become a secret leak with a friendlier name).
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
    /// `turn_end` lines only: how many calls the turn
    /// dispatched in total — the denominator of the
    /// effectiveness estimate in [`effectiveness_at`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub steps: Option<usize>,
    /// `turn_end` lines only: how many of those dispatches
    /// ran AFTER the turn's first STOP decision — the steps an
    /// active guard would have saved on a loop turn, or the work
    /// it would have cut on a turn that went on to complete.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub steps_after_stop: Option<usize>,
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
                eprintln!("[dias-core] loop guard shadow write failed: {e}");
            }
        }
        Err(e) => eprintln!("[dias-core] loop guard shadow open failed: {e}"),
    }
}

/// Append shadow events to this process's `$DIAS_HOME`.
pub fn emit_shadow_events(events: &[ShadowEvent]) {
    emit_shadow_events_at(&crate::server::state::dias_home_dir(), events);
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
    /// across the whole turn (not just consecutively).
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
    /// Ladder state: which signal NOTE'd this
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
/// holds the lock across an await.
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
    /// Error classes this turn has already produced: an error
    /// result is progress only when its
    /// class is new here — the information is "calls like this
    /// fail this way", learned once, not once per distinct text.
    seen_error_classes: HashSet<ErrorClass>,
    /// Total dispatches this turn: the effectiveness
    /// denominator on the `turn_end` line.
    total_dispatches: usize,
    /// Dispatch index of this turn's first STOP decision.
    first_stop_at: Option<usize>,
    /// The store home (learning): `Some` only when the wiring
    /// layer attached one. `None` = the guard is a pure state
    /// machine — no baselines, no learning — which is how every
    /// unit test and the original battery scenarios run.
    store_home: Option<PathBuf>,
    /// Learned baselines for the current (bot, surface), keyed
    /// by tool; loaded lazily from the store on first use.
    baselines: HashMap<String, f64>,
    baselines_key: Option<(String, GuardSurface)>,
    /// This turn's learning evidence: per tool, the longest
    /// closed retry episode, and the intervention tally per
    /// tool (`[note, refuse, stop]`; the turn-wide signal under
    /// [`TURN_WIDE_TOOL`]). Committed to the store by
    /// `finish_turn` only when the turn's outcome is clear.
    turn_samples: HashMap<String, usize>,
    turn_interventions: HashMap<String, [u64; 3]>,
    /// Per-tool open retry episode: consecutive results of the
    /// tool that produced nothing new for their call, since the
    /// tool's last progressing result.
    tool_episodes: HashMap<String, usize>,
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
            seen_error_classes: HashSet::new(),
            total_dispatches: 0,
            first_stop_at: None,
            store_home: None,
            baselines: HashMap::new(),
            baselines_key: None,
            turn_samples: HashMap::new(),
            turn_interventions: HashMap::new(),
            tool_episodes: HashMap::new(),
        }
    }

    pub fn mode(&self) -> LoopGuardMode {
        self.mode
    }

    /// Attach (or detach) the learning store home. The
    /// wiring layer attaches `$DIAS_HOME` for production turns;
    /// the battery's learning scenarios attach a scratch home.
    /// Baselines are (re)loaded lazily per (bot, surface), so
    /// attaching is cheap and safe at any point before dispatch.
    pub fn set_store_home(&mut self, home: Option<PathBuf>) {
        self.store_home = home;
        self.baselines.clear();
        self.baselines_key = None;
    }

    /// Load this (bot, surface)'s learned baselines from the
    /// store, once per key. A missing or corrupt store reads as
    /// "no baselines" — every threshold falls back to its prior,
    /// which is also exactly the rollback path: delete
    /// `stats.json` and learning is gone.
    fn ensure_baselines(&mut self, bot_id: &str) {
        if self.store_home.is_none() {
            return;
        }
        let key = (bot_id.to_string(), self.surface);
        if self.baselines_key.as_ref() == Some(&key) {
            return;
        }
        self.baselines_key = Some(key);
        self.baselines.clear();
        if let Some(home) = &self.store_home {
            let stats = load_stats_at(home);
            if let Some(bot) = stats.bots.get(bot_id) {
                for (tool, tool_stats) in &bot.tools {
                    if let Some(surface) = tool_stats.surfaces.get(self.surface.as_str()) {
                        if let Some(baseline) = surface.baseline {
                            self.baselines.insert(tool.clone(), baseline);
                        }
                    }
                }
            }
        }
    }

    /// The soft (NOTE) threshold for one signal on one tool: the
    /// prior from the budget function, unless a learned baseline
    /// exists for (this bot, this tool, this surface) — then the
    /// baseline, scaled by the same class factor the priors use
    /// and clamped by the same budget floor/ceiling. Learning
    /// therefore moves a threshold only inside the budget's own
    /// bounds.
    /// The no-progress signal is turn-wide, has no tool key, and
    /// always uses its prior.
    fn soft_threshold_for(&self, signal: Signal, class: ErrorClass, tool: Option<&str>) -> usize {
        let prior = soft_threshold(signal, class, self.max_turns);
        if signal == Signal::NoProgress {
            return prior;
        }
        let Some(tool) = tool else { return prior };
        let Some(baseline) = self.baselines.get(tool) else {
            return prior;
        };
        let mut learned = baseline.ceil().max(1.0) as usize;
        if signal == Signal::DeadCall && class == ErrorClass::Unknown {
            learned = ceil_div(learned * PRIORS.unknown_num, PRIORS.unknown_den);
        }
        clamped(learned, self.max_turns)
    }

    /// Subagent child loops are constructed before their depth is
    /// applied (subagent turns run the guard, under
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
        self.seen_error_classes.clear();
        self.total_dispatches = 0;
        self.first_stop_at = None;
        self.turn_samples.clear();
        self.turn_interventions.clear();
        self.tool_episodes.clear();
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
        // Learning bookkeeping: interventions are tallied per tool (the
        // turn-wide no-progress signal under the reserved key) for
        // the stats store, and the first STOP decision's dispatch
        // index is remembered for the effectiveness estimate.
        let tally_key = tool.unwrap_or(TURN_WIDE_TOOL).to_string();
        let slot = self.turn_interventions.entry(tally_key).or_insert([0; 3]);
        match kind {
            DecisionKind::Note => slot[0] += 1,
            DecisionKind::Refuse => slot[1] += 1,
            DecisionKind::Stop => {
                slot[2] += 1;
                if self.first_stop_at.is_none() {
                    self.first_stop_at = Some(self.total_dispatches);
                }
            }
        }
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
            steps: None,
            steps_after_stop: None,
        }
    }

    /// Pre-run check-and-record, called on the
    /// dispatch path before the call executes: the fingerprint's
    /// occurrence is recorded atomically with the ladder check,
    /// so a duplicate inside the SAME parallel batch already
    /// counts as a repetition. Returns the shadow events for the
    /// REFUSE / STOP rungs when a previously NOTE'd fingerprint
    /// is dispatched again, plus the verdict: in `shadow`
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
        self.ensure_baselines(bot_id);
        self.total_dispatches += 1;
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
    /// (classification source 1): malformed args, unknown tool and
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
    /// the same point where the old controller is consulted.
    pub fn record_result(&mut self, call_id: &str, observation: &str, is_error: bool) {
        if !self.mode.is_on() {
            return;
        }
        let Some(pending) = self.pending.remove(call_id) else {
            return;
        };
        let fp = pending.fp;
        let print = result_fingerprint(observation);
        // Classification happens before the progress judgement:
        // the class-novelty refinement below needs the class
        // (classification sources, in priority order, as before).
        let classification = if is_error {
            Some(classify_error(observation, pending.dispatch_error))
        } else {
            None
        };

        // Progress bit: the
        // result is new TO THIS TURN, or carries an image (always
        // new evidence). Novelty is judged at turn level, not per
        // call: a loop that varies its args slightly each time
        // while the world keeps answering the same thing is
        // exactly the "different args, going nowhere" case the
        // guard promises to catch, and it only shows up turn-wide.
        // (The per-call reading of the fourth progress source is
        // subsumed:
        // a result that differs meaningfully from this call's
        // earlier results has a different reduced fingerprint, so
        // it is turn-novel unless another call already produced
        // it — in which case it brought the turn nothing new.)
        // A blank observation is never progress, however novel.
        //
        // The error-class-novelty refinement: an ERROR result
        // is progress only when its error CLASS is new to this
        // turn. The original text-novelty rule made
        // six dead reads of six different missing files look like
        // six steps of progress, because each message names a
        // different file; but the information the turn gained is
        // "reads like this fail this way", learned once. The
        // class is the unit of information, not the text. This
        // changes only what counts as progress — error
        // classification itself, and with it the rule that a
        // heuristic-only error can never build a dead-call STOP,
        // is untouched; the no-progress signal is the sanctioned
        // independent path that now sees the family.
        let blank = observation.trim().is_empty();
        let novel_turn = print
            .fp
            .map(|f| !self.seen_results.contains(&f))
            .unwrap_or(false);
        let progress = if let Some((class, _)) = classification {
            !blank && self.seen_error_classes.insert(class)
        } else {
            !blank && (print.has_image || novel_turn)
        };
        if let Some(f) = print.fp {
            self.seen_results.insert(f);
        }
        if progress {
            self.no_progress_streak = 0;
        } else {
            self.no_progress_streak += 1;
        }

        let state = self.calls.entry(fp).or_default();
        // Learning episode (per TOOL — the baseline is keyed
        // by tool, and a retry with tweaked
        // args is a new fingerprint but the same tool's episode):
        // a result progresses FOR ITS CALL when it is a success
        // bringing something that call has not returned before
        // (or an image — always new evidence). A progressing
        // result closes the tool's current retry episode; its
        // length is the turn's sample for the tool. Failures and
        // identical repeats extend the episode. An episode still
        // open at turn end is censored — it never proved how many
        // attempts the tool would have needed.
        let call_progress = match classification {
            Some(_) => false,
            None => {
                print.has_image
                    || match print.fp {
                        Some(f) => state.last_result_fp != Some(f),
                        None => true,
                    }
            }
        };
        let tool = state.tool.clone();
        if call_progress {
            let episode = self.tool_episodes.get(&tool).copied().unwrap_or(0);
            if episode > 0 {
                let slot = self.turn_samples.entry(tool.clone()).or_insert(0);
                *slot = (*slot).max(episode);
            }
            self.tool_episodes.insert(tool, 0);
        } else {
            *self.tool_episodes.entry(tool).or_insert(0) += 1;
        }
        if let Some((class, source)) = classification {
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

    /// Post-batch evaluation: streaks that crossed
    /// their soft threshold become NOTE decisions; a no-progress
    /// streak at the ceiling becomes a STOP decision. In `active`
    /// mode the evaluation also carries the NOTE texts for the
    /// loop to inject and the STOP to enforce — a STOP parked by
    /// a dispatch-time verdict ([`Self::check_dispatch`]) first,
    /// else the no-progress ceiling reached by this batch. In
    /// `shadow` mode both stay empty: decisions are logged, the
    /// turn is never touched. `extra_progress` carries the one
    /// progress source dispatch cannot see — the turn's named
    /// deliverable changed content in this batch.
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
        self.ensure_baselines(bot_id);
        // First pass: decide (immutable reads only). Thresholds
        // come from `soft_threshold_for`: the budget-function
        // prior, or the learned baseline for this (bot, tool,
        // surface) when one exists — clamped either way.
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
                let threshold = self.soft_threshold_for(
                    Signal::DeadCall,
                    ErrorClass::Deterministic,
                    Some(&state.tool),
                );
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
            let threshold =
                self.soft_threshold_for(Signal::SameAnswer, ErrorClass::Unknown, Some(&state.tool));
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
        // injects into the conversation; in shadow mode the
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

    /// End-of-turn reconciliation line: emitted
    /// only when the guard produced at least one decision this
    /// turn, carrying how the turn ACTUALLY ended — a turn that
    /// went on to complete marks its decisions as possible false
    /// blocks; a turn the old controller or the budget killed
    /// marks them as catches. Silent turns log nothing.
    pub fn finish_turn(&mut self, bot_id: &str, stop_reason: &str) -> Vec<ShadowEvent> {
        // P4: learning runs at every turn end — including the
        // silent turns that are its main source of samples — and
        // is independent of the reconciliation line below (which
        // still only exists when the guard decided something).
        self.learn(bot_id, stop_reason);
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
            steps: Some(self.total_dispatches),
            steps_after_stop: self
                .first_stop_at
                .map(|at| self.total_dispatches.saturating_sub(at)),
        }]
    }

    /// Commit this turn's learning evidence to the stats store
    ///. Runs only when a store home is attached,
    /// the guard is on, and the turn's outcome is CLEAR (see
    /// [`classify_outcome`]): a user-stopped or otherwise
    /// ambiguous turn teaches nothing and leaves no trace in the
    /// store. Best-effort like the shadow writer — a failed store
    /// write is reported on stderr and never fails the turn.
    fn learn(&mut self, bot_id: &str, stop_reason: &str) {
        let Some(home) = self.store_home.clone() else {
            return;
        };
        if !self.mode.is_on() {
            return;
        }
        let Some(outcome) = classify_outcome(stop_reason) else {
            return;
        };
        let _guard = shadow_lock().lock().unwrap_or_else(|p| p.into_inner());
        let mut stats = load_stats_at(&home);
        let bot = stats.bots.entry(bot_id.to_string()).or_default();
        bot.outcomes.add(outcome);
        let surface = self.surface.as_str().to_string();
        let mut adjustments = Vec::new();
        for (tool, sample) in &self.turn_samples {
            let entry = bot
                .tools
                .entry(tool.clone())
                .or_default()
                .surfaces
                .entry(surface.clone())
                .or_default();
            let old = entry.baseline;
            let new = match old {
                None => *sample as f64,
                Some(old) => old + (*sample as f64 - old) / LEARN.ewma_den as f64,
            };
            entry.baseline = Some(new);
            entry.samples += 1;
            let significant = match old {
                None => true,
                Some(old) => (new - old).abs() >= LEARN.significant_delta,
            };
            if significant {
                adjustments.push(Adjustment {
                    ts: now_unix(),
                    bot_id: bot_id.to_string(),
                    tool: tool.clone(),
                    surface: surface.clone(),
                    old,
                    new,
                    samples: entry.samples,
                    outcome: outcome.as_str().to_string(),
                    session_id: self.session_id.clone(),
                });
            }
        }
        for (tool, counts) in &self.turn_interventions {
            let entry = bot
                .tools
                .entry(tool.clone())
                .or_default()
                .surfaces
                .entry(surface.clone())
                .or_default();
            entry.interventions.note += counts[0];
            entry.interventions.refuse += counts[1];
            entry.interventions.stop += counts[2];
        }
        if let Err(e) = save_stats_at(&home, &stats) {
            eprintln!("[dias-core] loop guard stats write failed: {e}");
            return;
        }
        if let Err(e) = append_adjustments_at(&home, &adjustments) {
            eprintln!("[dias-core] loop guard adjustments write failed: {e}");
        }
    }
}

// ---------------------------------------------------------------------------
// Learning layer: stats store, EWMA baselines, adjustments
// log, and the effectiveness estimate.
//
// The store is a single JSON file at `$DIAS_HOME/loop_guard/
// stats.json`, keyed bot → tool → surface (surfaces
// never mix; bots never mix — there is no code path that reads
// another bot's entry). It holds only aggregates: an EWMA
// baseline of "retry-episode length before progress", sample and
// intervention counters, and per-bot turn-outcome counters. No
// args, no observation content, no fingerprints — the shadow log
// already carries those, and the store must not become a second
// leak surface.
// ---------------------------------------------------------------------------

/// The reserved tool key under which the turn-wide no-progress
/// signal's interventions are tallied in the stats store (the
/// signal has no single tool to blame).
pub const TURN_WIDE_TOOL: &str = "__turn__";

/// Learning constants — the learning layer's only numbers, each
/// with its reason, beside the prior table.
struct LearnTable {
    /// EWMA denominator (α = 1/5): each clearly-ended turn moves
    /// a baseline one fifth of the way toward that turn's
    /// observation — fast enough to adapt within a handful of
    /// turns, slow enough that one odd turn cannot swing a
    /// threshold by more than a step.
    ewma_den: usize,
    /// An adjustment is written to `adjustments.jsonl` when a
    /// baseline is created or moves by at least half a step —
    /// smaller drifts are normal EWMA weather, not decisions
    /// worth an audit line.
    significant_delta: f64,
}

const LEARN: LearnTable = LearnTable {
    ewma_den: 5,
    significant_delta: 0.5,
};

/// How a turn ended, for learning eligibility.
/// Only clear outcomes teach; a turn the user stopped mid-flight
/// or that died ambiguously carries no trustworthy label.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnOutcome {
    Completed,
    GuardStop,
    EarlyExit,
    WatchdogCut,
    MaxTurns,
}

impl TurnOutcome {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::GuardStop => "guard_stop",
            Self::EarlyExit => "early_exit",
            Self::WatchdogCut => "watchdog_cut",
            Self::MaxTurns => "max_turns",
        }
    }
}

/// Map a turn's stop reason to its learning outcome, or `None`
/// when the outcome is ambiguous (user cancel, token-budget
/// exhaustion, an error) and the turn must teach nothing.
pub fn classify_outcome(stop_reason: &str) -> Option<TurnOutcome> {
    if stop_reason == "ok" {
        Some(TurnOutcome::Completed)
    } else if stop_reason.starts_with("early_exit:loop_guard:") {
        Some(TurnOutcome::GuardStop)
    } else if stop_reason.starts_with("early_exit:") {
        Some(TurnOutcome::EarlyExit)
    } else if stop_reason.starts_with("watchdog:") {
        Some(TurnOutcome::WatchdogCut)
    } else if stop_reason == "max_turns" {
        Some(TurnOutcome::MaxTurns)
    } else {
        None
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OutcomeCounts {
    #[serde(default)]
    pub completed: u64,
    #[serde(default)]
    pub guard_stop: u64,
    #[serde(default)]
    pub early_exit: u64,
    #[serde(default)]
    pub watchdog_cut: u64,
    #[serde(default)]
    pub max_turns: u64,
}

impl OutcomeCounts {
    fn add(&mut self, outcome: TurnOutcome) {
        match outcome {
            TurnOutcome::Completed => self.completed += 1,
            TurnOutcome::GuardStop => self.guard_stop += 1,
            TurnOutcome::EarlyExit => self.early_exit += 1,
            TurnOutcome::WatchdogCut => self.watchdog_cut += 1,
            TurnOutcome::MaxTurns => self.max_turns += 1,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct InterventionCounts {
    #[serde(default)]
    pub note: u64,
    #[serde(default)]
    pub refuse: u64,
    #[serde(default)]
    pub stop: u64,
}

/// One (bot, tool, surface) cell of the stats store.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SurfaceStats {
    /// EWMA baseline: retry-episode length this pair usually
    /// needs before progress. `None` until the
    /// first clear turn leaves a sample.
    #[serde(default)]
    pub baseline: Option<f64>,
    /// How many clear turns have contributed a sample.
    #[serde(default)]
    pub samples: u64,
    #[serde(default)]
    pub interventions: InterventionCounts,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ToolStats {
    /// Keyed by surface (`chat` | `subagent`).
    #[serde(default)]
    pub surfaces: HashMap<String, SurfaceStats>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BotStats {
    #[serde(default)]
    pub outcomes: OutcomeCounts,
    #[serde(default)]
    pub tools: HashMap<String, ToolStats>,
}

/// The whole stats store (`$DIAS_HOME/loop_guard/stats.json`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GuardStats {
    pub version: u32,
    #[serde(default)]
    pub bots: HashMap<String, BotStats>,
}

impl Default for GuardStats {
    fn default() -> Self {
        Self {
            version: 1,
            bots: HashMap::new(),
        }
    }
}

pub fn stats_path_at(home: &Path) -> PathBuf {
    home.join("loop_guard").join("stats.json")
}

pub fn adjustments_path_at(home: &Path) -> PathBuf {
    home.join("loop_guard").join("adjustments.jsonl")
}

/// Read the stats store. A missing or corrupt file reads as an
/// empty store — learning degrades to priors, never to a crash,
/// and deleting the file is the rollback.
pub fn load_stats_at(home: &Path) -> GuardStats {
    match std::fs::read_to_string(stats_path_at(home)) {
        Ok(text) => serde_json::from_str(&text).unwrap_or_default(),
        Err(_) => GuardStats::default(),
    }
}

/// Write the stats store atomically (temp file + rename) with
/// owner-only permissions, like the other stores under
/// `$DIAS_HOME`.
pub fn save_stats_at(home: &Path, stats: &GuardStats) -> std::io::Result<()> {
    let dir = home.join("loop_guard");
    std::fs::create_dir_all(&dir)?;
    let body = serde_json::to_string_pretty(stats).map_err(std::io::Error::other)?;
    let tmp = dir.join("stats.json.tmp");
    std::fs::write(&tmp, body)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp, stats_path_at(home))
}

/// One line of `adjustments.jsonl`: a baseline that was created
/// or moved significantly, with the evidence that moved it
/// (the audit trail that makes a bad adjustment traceable
/// and the store rollback a deliberate act).
#[derive(Debug, Clone, Serialize)]
pub struct Adjustment {
    pub ts: i64,
    pub bot_id: String,
    pub tool: String,
    pub surface: String,
    pub old: Option<f64>,
    pub new: f64,
    pub samples: u64,
    pub outcome: String,
    pub session_id: String,
}

fn append_adjustments_at(home: &Path, adjustments: &[Adjustment]) -> std::io::Result<()> {
    if adjustments.is_empty() {
        return Ok(());
    }
    let mut body = String::new();
    for adjustment in adjustments {
        let line = serde_json::to_string(adjustment).map_err(std::io::Error::other)?;
        body.push_str(&line);
        body.push('\n');
    }
    let path = adjustments_path_at(home);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&path)?;
    file.write_all(body.as_bytes())
}

/// The effectiveness estimate, computed from
/// `shadow.jsonl`: what the guard decided, how its STOPs
/// reconciled against real turn endings, and the step-denominated
/// pair — steps an active guard would have saved on loop turns
/// vs work it would have cut on turns that completed anyway.
///
/// A token-denominated figure cannot be computed exactly
/// from today's logs: `usage.jsonl`
/// rows carry a bot id but NO session id, so a turn's token total
/// cannot be joined to the turn its STOP decision belongs to.
/// What is missing is precisely that one field; the step pair
/// below is the computable, graduation-usable form.
#[derive(Debug, Clone, Default, Serialize)]
pub struct EffectivenessReport {
    /// Sessions in which the guard produced ≥1 decision.
    pub turns_with_decisions: usize,
    pub notes: usize,
    pub refuses: usize,
    pub stops: usize,
    /// STOP decisions in sessions whose `turn_end` is known.
    pub stops_reconciled: usize,
    /// STOPs whose turn went on to complete (`ok`) — possible
    /// false blocks, by the reconciliation rule.
    pub possible_false_blocks: usize,
    /// Σ dispatches after the first STOP decision, over turns
    /// that did NOT complete — work an active guard would have
    /// saved.
    pub saved_steps_estimate: usize,
    /// Σ dispatches after the first STOP decision, over turns
    /// that completed anyway — work an active guard would have
    /// cut.
    pub false_block_step_cost: usize,
}

pub fn effectiveness_at(home: &Path) -> EffectivenessReport {
    let mut report = EffectivenessReport::default();
    let Ok(text) = std::fs::read_to_string(shadow_path_at(home)) else {
        return report;
    };
    // session → (saw a STOP decision, turn_end line)
    let mut sessions: HashMap<String, (bool, Option<Value>)> = HashMap::new();
    for line in text.lines() {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let Some(session) = value.get("session_id").and_then(Value::as_str) else {
            continue;
        };
        let kind = value.get("kind").and_then(Value::as_str).unwrap_or("");
        let entry = sessions.entry(session.to_string()).or_insert((false, None));
        match kind {
            "note" => report.notes += 1,
            "refuse" => report.refuses += 1,
            "stop" => {
                report.stops += 1;
                entry.0 = true;
            }
            "turn_end" => entry.1 = Some(value.clone()),
            _ => {}
        }
    }
    for (_, (saw_stop, turn_end)) in &sessions {
        if turn_end.is_some() {
            report.turns_with_decisions += 1;
        }
        if !saw_stop {
            continue;
        }
        let Some(end) = turn_end else { continue };
        report.stops_reconciled += 1;
        let after = end
            .get("steps_after_stop")
            .and_then(Value::as_u64)
            .unwrap_or(0) as usize;
        if end.get("stop_reason").and_then(Value::as_str) == Some("ok") {
            report.possible_false_blocks += 1;
            report.false_block_step_cost += after;
        } else {
            report.saved_steps_estimate += after;
        }
    }
    report
}

#[cfg(test)]
#[path = "loop_guard_tests.rs"]
mod tests;
